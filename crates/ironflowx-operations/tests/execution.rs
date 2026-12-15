//! Execution operations through the engine: the fence on every call that names a lease, leases
//! lost and released, claims that race, and a run's end with its event.

use std::collections::BTreeSet;
use std::sync::Arc;

#[path = "support/claim.rs"]
mod claim;
mod json_docs;

use claim::claim_after_fold;
use ironflowx_cell::ManualClock;
use ironflowx_core::limits::{
    MAX_DATA_BYTES, MAX_ERROR_CODE_BYTES, MAX_ERROR_MESSAGE_BYTES, MAX_STEP_INPUT_BYTES,
    MAX_STEP_NAME_BYTES,
};
use ironflowx_core::{Clock, ErrorKind, Lease, RunId, Scope, Timestamp};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, Call, ClaimRunRequest, CompleteRunRequest, CompleteStepRequest,
    CreateKeyRequest, EmitRequest, FailRunRequest, FailStepRequest, GetEventRequest, GetRunRequest,
    HeartbeatRequest, ListEventsRequest, ListFunctionsRequest, ListRunsRequest, OpError,
    Operations, PutFunctionRequest, ReleaseRunRequest, Run, RunStatus, StartRunRequest,
    WhoamiRequest,
};

const T: i64 = 1_800_000_000_000;

struct Fixture {
    engine: Engine,
    admin: Call,
    executor: Call,
    other: Call,
    clock: ManualClock,
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let engine = opened.engine;
    let admin = Call::with_key(opened.minted.unwrap());
    let mut execute = Vec::new();
    for _ in 0..2 {
        let req = CreateKeyRequest {
            scopes: BTreeSet::from([Scope::Execute]),
            ..CreateKeyRequest::default()
        };
        execute.push(Call::with_key(
            engine.create_key(&admin, req).await.unwrap().key,
        ));
    }
    let other = execute.pop().unwrap();
    let executor = execute.pop().unwrap();
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        ..PutFunctionRequest::default()
    };
    engine.put_function(&admin, put).await.unwrap();
    Fixture {
        engine,
        admin,
        executor,
        other,
        clock,
        _dir: dir,
    }
}

impl Fixture {
    async fn start(&self) -> String {
        let req = StartRunRequest {
            function: "charge".into(),
            ..StartRunRequest::default()
        };
        let started = self.engine.start_run(&self.admin, req).await.unwrap();
        started.run_id.to_string()
    }

    async fn claim(&self, run_id: &str) -> Lease {
        self.claim_as(&self.executor, run_id)
            .await
            .expect("a due run")
    }

    async fn claim_as(&self, cx: &Call, run_id: &str) -> Option<Lease> {
        let claim = claim_after_fold(&self.engine, &self.admin, Some(run_id), cx, claim_req())
            .await
            .unwrap();
        claim.map(|c| c.lease)
    }

    async fn run(&self, run_id: &str) -> Run {
        let req = GetRunRequest {
            run_id: run_id.to_owned(),
            ..GetRunRequest::default()
        };
        self.engine.get_run(&self.admin, req).await.unwrap()
    }

    /// Calls `call` on `lease` as `cx`, keeping only how it failed.
    async fn call(&self, call: &str, cx: &Call, lease: &str) -> Result<(), OpError> {
        let lease = lease.to_owned();
        match call {
            "begin" => {
                let req = BeginStepRequest {
                    lease,
                    position: 1,
                    name: "pay".into(),
                    ..BeginStepRequest::default()
                };
                self.engine.begin_step(cx, req).await.map(drop)
            }
            "complete-step" => {
                let req = CompleteStepRequest {
                    lease,
                    position: 1,
                    output: None,
                };
                self.engine.complete_step(cx, req).await.map(drop)
            }
            "fail-step" => {
                let req = FailStepRequest {
                    lease,
                    position: 1,
                    message: "refused".into(),
                    ..FailStepRequest::default()
                };
                self.engine.fail_step(cx, req).await.map(drop)
            }
            "fail" => {
                let req = FailRunRequest {
                    lease,
                    message: Some("refused".into()),
                    ..FailRunRequest::default()
                };
                self.engine.fail_run(cx, req).await.map(drop)
            }
            "complete" => {
                let req = CompleteRunRequest {
                    lease,
                    steps: 1,
                    output: None,
                };
                self.engine.complete_run(cx, req).await.map(drop)
            }
            // A heartbeat of one lease: its one result.
            "heartbeat" => {
                let req = HeartbeatRequest {
                    leases: vec![lease],
                };
                let results = self.engine.heartbeat(cx, req).await?.results;
                let [result] = results.as_slice() else {
                    panic!("one result: {results:?}");
                };
                result.clone().map(drop)
            }
            "release" => {
                let req = ReleaseRunRequest { lease };
                self.engine.release_run(cx, req).await.map(drop)
            }
            _ => unreachable!(),
        }
    }
}

/// Every call that names a lease.
const CALLS: [&str; 7] = [
    "begin",
    "complete-step",
    "fail-step",
    "complete",
    "fail",
    "heartbeat",
    "release",
];

/// RUN-1/8 with admitted execute keys. Model each turn's owner and keep the old leases to
/// check that every new claim revokes the earlier turns, even when a key takes the run again.
#[tokio::test]
async fn execution_model_fences_admitted_keys() {
    let f = fixture().await;
    let id = f.start().await;
    let keys = [&f.executor, &f.other];
    let mut history = Vec::<String>::new();
    for (turn, owner) in (1..).zip([0, 1, 1, 0]) {
        let lease = f.claim_as(keys[owner], &id).await.unwrap();
        assert_eq!((lease.run.to_string(), lease.execution), (id.clone(), turn));
        let before = f.run(&id).await;
        for (index, name) in CALLS
            .iter()
            .cycle()
            .skip(owner)
            .take(CALLS.len())
            .enumerate()
        {
            let err = f
                .call(name, keys[1 - owner], &lease.to_string())
                .await
                .unwrap_err();
            assert_eq!(
                (err.kind, err.hint.as_deref()),
                (ErrorKind::Conflict, Some("another key holds this lease")),
                "RUN-1 turn {turn}, call {name}",
            );
            for prior in &history {
                let err = f.call(name, keys[index % 2], prior).await.unwrap_err();
                assert_eq!(
                    (err.kind, err.hint.as_deref()),
                    (
                        ErrorKind::Conflict,
                        Some("this execution was superseded: stop working on this run")
                    ),
                    "RUN-1 turn {turn}, call {name}",
                );
            }
            assert_eq!(f.run(&id).await, before, "RUN-1 turn {turn}, call {name}");
        }
        let text = lease.to_string();
        f.call("release", keys[owner], &text).await.unwrap();
        assert_eq!(f.run(&id).await.status, RunStatus::Queued);
        history.push(text);
    }
    f.engine.close().await;
}

/// RUN-1: every call that names a lease meets the fence, in its order, and a refused one changes
/// nothing a client can read.
#[tokio::test]
async fn the_fence_holds_every_call_that_names_a_lease() {
    let f = fixture().await;
    let run_id = f.start().await;
    let lease = f.claim(&run_id).await;
    // Step 1 open, so each call below would act if the fence let it.
    f.call("begin", &f.executor, &lease.to_string())
        .await
        .unwrap();
    let unknown = Lease {
        run: "0190b5f0-0000-7000-8000-000000000999".parse().unwrap(),
        execution: 1,
    };
    let stale = Lease {
        execution: 2,
        ..lease
    };
    let superseded = Some("this execution was superseded: stop working on this run");
    let foreign = Some("another key holds this lease");
    let cases = [
        (unknown.to_string(), &f.executor, ErrorKind::NotFound, None),
        (
            "not-a-lease".to_owned(),
            &f.executor,
            ErrorKind::NotFound,
            None,
        ),
        (
            stale.to_string(),
            &f.executor,
            ErrorKind::Conflict,
            superseded,
        ),
        (lease.to_string(), &f.other, ErrorKind::Conflict, foreign),
        // Wrong in both: the first failure answers.
        (stale.to_string(), &f.other, ErrorKind::Conflict, superseded),
    ];
    for call in CALLS {
        for (lease, cx, kind, hint) in &cases {
            let before = f.run(&run_id).await;
            let err = f.call(call, cx, lease).await.unwrap_err();
            assert_eq!(
                (err.kind, err.hint.as_deref()),
                (*kind, *hint),
                "{call} {lease}"
            );
            assert!(!err.kind.retryable());
            assert_eq!(f.run(&run_id).await, before, "{call} {lease}");
        }
    }
    let run = f.run(&run_id).await;
    assert_eq!(
        (run.status, run.step.as_deref()),
        (RunStatus::Running, Some("pay"))
    );
    // Superseded for real: the lease lapsed and another key claimed the run.
    f.clock.step(60_000);
    let second = f
        .claim_as(&f.other, &run_id)
        .await
        .expect("a lapsed lease is taken");
    assert_eq!(second.execution, 2);
    for call in CALLS {
        let before = f.run(&run_id).await;
        let err = f
            .call(call, &f.executor, &lease.to_string())
            .await
            .unwrap_err();
        assert_eq!(
            (err.kind, err.hint.as_deref()),
            (ErrorKind::Conflict, superseded),
            "{call}"
        );
        assert_eq!(f.run(&run_id).await, before, "{call}");
    }
    let run = f.run(&run_id).await;
    assert_eq!((run.execution, run.lost_leases), (2, 1));
    f.engine.close().await;
}

async fn assert_request_refusals<Request, Answer: std::fmt::Debug>(
    operation: &str,
    requests: impl Fn(&str) -> Vec<(&'static str, Request)>,
    execute: impl AsyncFn(&Engine, &Call, Request) -> Result<Answer, OpError>,
) {
    let f = fixture().await;
    let id = f.start().await;
    let current = f.claim(&id).await;
    let mismatched = Lease {
        execution: current.execution + 1,
        ..current
    };
    let unknown = "0190b5f0-0000-7000-8000-000000000999.1";

    for (lease, cx) in [
        (unknown.to_owned(), &f.executor),
        (mismatched.to_string(), &f.executor),
        (current.to_string(), &f.other),
    ] {
        for (case, request) in requests(&lease) {
            let before = f.run(&id).await;
            let answer = execute(&f.engine, cx, request).await;
            let context = format!("{operation}: {case} with {lease}");
            assert_eq!(f.run(&id).await, before, "{context}");
            let err = answer.expect_err(&context);
            assert_eq!(err.kind, ErrorKind::Invalid, "{context}");
        }
    }
    f.engine.close().await;
}

fn invalid_json_values(max: usize) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("syntax", b"{".to_vec()),
        ("extra value", b"0 0".to_vec()),
        ("UTF-8", b"\"\xff\"".to_vec()),
        (
            "depth",
            format!("{}0{}", "[".repeat(128), "]".repeat(128)).into_bytes(),
        ),
        ("number range", b"1e400".to_vec()),
        (
            "duplicate key after unescaping",
            br#"{"x":0,"\u0078":1}"#.to_vec(),
        ),
        ("NUL in a key", br#"{"\u0000":0}"#.to_vec()),
        ("NUL in a string", br#""\u0000""#.to_vec()),
        ("unpaired surrogate", br#""\uD800""#.to_vec()),
        (
            "top-level reserved key",
            br#"{"\u0024redacted":0}"#.to_vec(),
        ),
        ("size", format!("\"{}\"", "x".repeat(max - 1)).into_bytes()),
    ]
}

#[tokio::test]
async fn malformed_begin_step_is_invalid_before_the_fence() {
    assert_request_refusals(
        "begin_step",
        |lease| {
            let valid = BeginStepRequest {
                lease: lease.into(),
                position: 1,
                name: "pay".into(),
                ..BeginStepRequest::default()
            };
            let mut requests = vec![(
                "zero position",
                BeginStepRequest {
                    position: 0,
                    ..valid.clone()
                },
            )];
            requests.extend(
                [
                    ("empty name", String::new()),
                    (
                        "name exceeds byte limit",
                        "é".repeat(MAX_STEP_NAME_BYTES / 2) + "a",
                    ),
                    ("control character in name", "pay\u{0085}".into()),
                ]
                .map(|(case, name)| {
                    (
                        case,
                        BeginStepRequest {
                            name,
                            ..valid.clone()
                        },
                    )
                }),
            );
            requests.extend(invalid_json_values(MAX_STEP_INPUT_BYTES).into_iter().map(
                |(case, input)| {
                    (
                        case,
                        BeginStepRequest {
                            input: Some(input),
                            ..valid.clone()
                        },
                    )
                },
            ));
            requests
        },
        async |engine, cx, request| engine.begin_step(cx, request).await,
    )
    .await;
}

#[tokio::test]
async fn malformed_complete_step_is_invalid_before_the_fence() {
    assert_request_refusals(
        "complete_step",
        |lease| {
            let mut requests = vec![(
                "zero position",
                CompleteStepRequest {
                    lease: lease.into(),
                    position: 0,
                    output: None,
                },
            )];
            requests.extend(invalid_json_values(MAX_DATA_BYTES).into_iter().map(
                |(case, output)| {
                    (
                        case,
                        CompleteStepRequest {
                            lease: lease.into(),
                            position: 1,
                            output: Some(output),
                        },
                    )
                },
            ));
            requests
        },
        async |engine, cx, request| engine.complete_step(cx, request).await,
    )
    .await;
}

#[tokio::test]
async fn malformed_complete_run_is_invalid_before_the_fence() {
    assert_request_refusals(
        "complete_run",
        |lease| {
            invalid_json_values(MAX_DATA_BYTES)
                .into_iter()
                .map(|(case, output)| {
                    (
                        case,
                        CompleteRunRequest {
                            lease: lease.into(),
                            steps: 0,
                            output: Some(output),
                        },
                    )
                })
                .collect()
        },
        async |engine, cx, request| engine.complete_run(cx, request).await,
    )
    .await;
}

fn malformed_failure_reports(lease: &str) -> impl Iterator<Item = (&'static str, FailStepRequest)> {
    [
        ("empty code", Some(String::new()), "m".into(), None),
        (
            "code exceeds byte limit",
            Some("é".repeat(MAX_ERROR_CODE_BYTES / 2) + "a"),
            "m".into(),
            None,
        ),
        ("NUL in code", Some("c\0".into()), "m".into(), None),
        (
            "owned code",
            Some("ironflowx.example".into()),
            "m".into(),
            None,
        ),
        ("empty message", None, String::new(), None),
        (
            "message exceeds byte limit",
            None,
            "é".repeat(MAX_ERROR_MESSAGE_BYTES / 2) + "a",
            None,
        ),
        ("NUL in message", None, "m\0".into(), None),
        ("retry delay exceeds limit", None, "m".into(), Some(86_401)),
    ]
    .into_iter()
    .map(|(case, code, message, retry_after_seconds)| {
        (
            case,
            FailStepRequest {
                lease: lease.into(),
                position: 1,
                code,
                message,
                retry_after_seconds,
                ..FailStepRequest::default()
            },
        )
    })
}

#[tokio::test]
async fn malformed_fail_step_is_invalid_before_the_fence() {
    assert_request_refusals(
        "fail_step",
        |lease| {
            let zero = FailStepRequest {
                lease: lease.into(),
                position: 0,
                message: "refused".into(),
                ..FailStepRequest::default()
            };
            std::iter::once(("zero position", zero))
                .chain(malformed_failure_reports(lease))
                .collect()
        },
        async |engine, cx, request| engine.fail_step(cx, request).await,
    )
    .await;
}

#[tokio::test]
async fn malformed_fail_run_is_invalid_before_the_fence() {
    assert_request_refusals(
        "fail_run",
        |lease| {
            let missing = FailRunRequest {
                lease: lease.into(),
                ..FailRunRequest::default()
            };
            malformed_failure_reports(lease)
                .map(|(case, step)| {
                    (
                        case,
                        FailRunRequest {
                            lease: step.lease,
                            code: step.code,
                            message: Some(step.message),
                            retry_after_seconds: step.retry_after_seconds,
                            ..FailRunRequest::default()
                        },
                    )
                })
                .chain(fail_run_field_conflicts(lease))
                .chain([("neither failed_step nor message", missing)])
                .collect()
        },
        async |engine, cx, request| engine.fail_run(cx, request).await,
    )
    .await;
}

#[tokio::test]
async fn malformed_heartbeat_batch_is_invalid_before_the_fence() {
    // These are whole-request refusals. An item and ReleaseRun have only a lease.
    assert_request_refusals(
        "heartbeat_batch",
        |lease| {
            [
                ("empty batch", vec![]),
                (
                    "oversized batch",
                    (1..=101)
                        .map(|n| format!("{}.{n}", lease.rsplit_once('.').unwrap().0))
                        .collect(),
                ),
                ("duplicate lease", vec![lease.into(), lease.into()]),
            ]
            .into_iter()
            .map(|(case, leases)| (case, HeartbeatRequest { leases }))
            .collect()
        },
        async |engine, cx, request| engine.heartbeat(cx, request).await,
    )
    .await;
}

/// The fence's table for a released run: until the next claim its execution's calls are
/// `Conflict`, "this execution is over", changing nothing, and its release answers the same due
/// time; the next claim, at once, counts nothing.
#[tokio::test]
async fn a_released_execution_is_over_until_the_next_claim() {
    let f = fixture().await;
    let run_id = f.start().await;
    let lease = f.claim(&run_id).await.to_string();
    f.call("begin", &f.executor, &lease).await.unwrap();
    let req = || ReleaseRunRequest {
        lease: lease.clone(),
    };
    f.clock.step(1_000);
    let due_at = f.engine.release_run(&f.executor, req()).await.unwrap();
    assert_eq!(due_at, Timestamp::from_millis(T + 1_000));
    let run = f.run(&run_id).await;
    assert_eq!(
        (run.status, run.due_at, run.lease_until, run.step.as_deref()),
        (RunStatus::Queued, Some(due_at), None, Some("pay"))
    );
    f.clock.step(1_000);
    let over = Some("this execution is over");
    for call in ["begin", "complete-step", "complete", "heartbeat"] {
        let before = f.run(&run_id).await;
        let err = f.call(call, &f.executor, &lease).await.unwrap_err();
        assert_eq!(
            (err.kind, err.hint.as_deref()),
            (ErrorKind::Conflict, over),
            "{call}"
        );
        assert_eq!(f.run(&run_id).await, before, "{call}");
    }
    let before = f.run(&run_id).await;
    let err = f
        .engine
        .fail_run(&f.executor, fail_run_at(&lease, 1))
        .await
        .unwrap_err();
    assert_eq!((err.kind, err.hint.as_deref()), (ErrorKind::Conflict, over));
    assert_eq!(f.run(&run_id).await, before);
    let before = f.run(&run_id).await;
    assert_eq!(f.engine.release_run(&f.executor, req()).await, Ok(due_at));
    assert_eq!(f.run(&run_id).await, before, "a release sent again");
    let next = f.claim_as(&f.other, &run_id).await.expect("due at once");
    let run = f.run(&run_id).await;
    assert_eq!((next.execution, run.lost_leases), (2, 0));
    f.engine.close().await;
}

/// RUN-8: 50 claims racing for one run, queued and then with its lease lapsed: one takes it each
/// time, and the execution number goes up by one.
#[tokio::test]
async fn of_50_claims_racing_for_one_run_one_takes_it() {
    let f = fixture().await;
    let run_id = f.start().await;
    let Fixture {
        engine,
        clock,
        admin,
        ..
    } = f;
    let engine = Arc::new(engine);
    let req = GetRunRequest {
        run_id: run_id.clone(),
        ..GetRunRequest::default()
    };
    for execution in [1, 2] {
        // Fold the start or the previous lease before the claims race each other.
        engine.get_run(&admin, req.clone()).await.unwrap();
        let mut racing = tokio::task::JoinSet::new();
        for i in 0..50 {
            let engine = engine.clone();
            racing.spawn(async move {
                let cx = engine.embedder_call(&format!("racer-{i}")).unwrap();
                engine.claim_run(&cx, claim_req()).await.unwrap()
            });
        }
        let claims: Vec<_> = racing.join_all().await.into_iter().flatten().collect();
        let [claim] = claims.as_slice() else {
            panic!("one claim takes the run: {claims:?}");
        };
        assert_eq!(claim.lease.execution, execution);
        assert_eq!(claim.lease.run.to_string(), run_id);
        clock.step(60_000);
    }
    let run = engine.get_run(&admin, req).await.unwrap();
    assert_eq!((run.execution, run.lost_leases), (2, 1));
    let engine = Arc::try_unwrap(engine).ok().expect("the racers are done");
    engine.close().await;
}

/// RUN-9 through the engine: one lost lease counts 1, and the tenth in a row fails the run with
/// `ironflowx.executor_lost` and `ironflowx.run.failed`, emitted as the key whose claim failed it.
#[tokio::test]
async fn the_tenth_lost_lease_fails_the_run_with_its_event() {
    let f = fixture().await;
    let run_id = f.start().await;
    f.claim(&run_id).await;
    for lost in 1..=9 {
        f.clock.step(60_000);
        f.claim_as(&f.other, &run_id)
            .await
            .expect("a lapsed lease is taken");
        assert_eq!(f.run(&run_id).await.lost_leases, lost);
    }
    f.clock.step(60_000);
    assert_eq!(f.claim_as(&f.executor, &run_id).await, None);
    let run = f.run(&run_id).await;
    let error = run.error.clone().expect("an error");
    assert_eq!(
        (
            run.status,
            run.execution,
            run.lost_leases,
            error.code.as_deref().unwrap()
        ),
        (RunStatus::Failed, 10, 10, "ironflowx.executor_lost")
    );
    assert_eq!(
        (run.ended_at, run.lease_until),
        (Some(Timestamp::from_millis(T + 600_000)), None)
    );
    let events = f.engine.list_events(
        &f.admin,
        ListEventsRequest {
            limit: None,
            cursor: None,
            name: None,
        },
    );
    let events = events.await.unwrap().events;
    let [event] = events.as_slice() else {
        panic!("one event: {events:?}");
    };
    let me = f
        .engine
        .whoami(&f.executor, WhoamiRequest {})
        .await
        .unwrap();
    assert_eq!(event.name, "ironflowx.run.failed");
    assert_eq!(
        event.emitted_by.to_string(),
        format!("key:{}", me.key_id.expect("a key's call"))
    );
    let data = format!(
        r#"{{"run_id":"{run_id}","function":"charge","code":"v1","error":{{"code":"ironflowx.executor_lost","message":"{}"}}}}"#,
        error.message
    );
    assert_eq!(String::from_utf8(event.data.clone()).unwrap(), data);
    f.engine.close().await;
}

/// RUN-2, TEN-6: a run's end is `ironflowx.run.completed`, emitted as the key that completed it,
/// naming the run, its function and code label, and no output. Its execution is over then.
#[tokio::test]
async fn a_completed_run_is_an_event_of_its_executor() {
    let f = fixture().await;
    let run_id = f.start().await;
    let lease = f.claim(&run_id).await;
    let req = CompleteRunRequest {
        lease: lease.to_string(),
        steps: 0,
        output: Some(br#"{"ok": true}"#.to_vec()),
    };
    let end = f
        .engine
        .complete_run(&f.executor, req.clone())
        .await
        .unwrap();
    assert_eq!(
        (end.run_id.to_string(), end.status),
        (run_id.clone(), RunStatus::Completed)
    );
    // Sent again: the same answer, and no second event.
    let again = f.engine.complete_run(&f.executor, req).await.unwrap();
    assert_eq!(again, end);
    let events = f.engine.list_events(
        &f.admin,
        ListEventsRequest {
            limit: None,
            cursor: None,
            name: None,
        },
    );
    let events = events.await.unwrap().events;
    let [event] = events.as_slice() else {
        panic!("one event: {events:?}");
    };
    let me = f
        .engine
        .whoami(&f.executor, WhoamiRequest {})
        .await
        .unwrap();
    assert_eq!(event.name, "ironflowx.run.completed");
    assert_eq!(
        event.emitted_by.to_string(),
        format!("key:{}", me.key_id.expect("a key's call"))
    );
    let data = format!(r#"{{"run_id":"{run_id}","function":"charge","code":"v1"}}"#);
    assert_eq!(String::from_utf8(event.data.clone()).unwrap(), data);
    assert_eq!(
        (event.version, &event.metadata, &event.idempotency_key),
        (1, &None, &None)
    );
    let run = f.run(&run_id).await;
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.output.as_deref(), Some(br#"{"ok": true}"#.as_slice()));
    assert_eq!(run.ended_at, Some(Timestamp::from_millis(T)));
    assert_eq!((run.execution, run.lease_until), (1, None));
    // Its execution is over: a heartbeat of its lease and its release change nothing.
    let over = (ErrorKind::Conflict, Some("this execution is over"));
    for call in ["heartbeat", "release"] {
        let err = f
            .call(call, &f.executor, &lease.to_string())
            .await
            .unwrap_err();
        assert_eq!((err.kind, err.hint.as_deref()), over, "{call}");
        assert_eq!(f.run(&run_id).await, run, "{call}");
    }
    f.engine.close().await;
}

/// A start answers its run, queued, due at once, with a `null` input and no duplicate; an unknown
/// function, to start or to read, or run, is `NotFound`.
#[tokio::test]
async fn a_started_run_reads_back_queued() {
    let f = fixture().await;
    let req = StartRunRequest {
        function: "charge".into(),
        ..StartRunRequest::default()
    };
    let started = f.engine.start_run(&f.admin, req).await.unwrap();
    assert!(!started.duplicate);
    let run = f.run(&started.run_id.to_string()).await;
    let me = f.engine.whoami(&f.admin, WhoamiRequest {}).await.unwrap();
    assert_eq!(run.status, RunStatus::Queued);
    assert_eq!(run.input.as_deref(), Some(b"null".as_slice()));
    assert_eq!(run.event_id, None, "a started run has no event");
    assert_eq!(run.due_at, Some(Timestamp::from_millis(T)));
    assert_eq!(
        run.created_by.to_string(),
        format!("key:{}", me.key_id.expect("a key's call"))
    );
    assert_eq!((run.execution, run.steps, run.lease_until), (0, 0, None));
    let req = StartRunRequest {
        function: "refund".into(),
        ..StartRunRequest::default()
    };
    let err = f.engine.start_run(&f.admin, req).await.unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (ErrorKind::NotFound, "function not found")
    );
    let req = ironflowx_proto::GetFunctionRequest {
        name: "refund".into(),
    };
    let err = f.engine.get_function(&f.admin, req).await.unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (ErrorKind::NotFound, "function not found")
    );
    for id in ["0190b5f0-0000-7000-8000-000000000999", "not-an-id"] {
        let req = GetRunRequest {
            run_id: id.into(),
            ..GetRunRequest::default()
        };
        let err = f.engine.get_run(&f.admin, req).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::NotFound, "run not found")
        );
    }
    f.engine.close().await;
}

/// The Errors row: `list_functions` with a cursor that does not decode, or that another
/// incarnation issued, is `Invalid`; this engine's own continues the list.
#[tokio::test]
async fn a_function_cursor_that_does_not_decode_or_is_another_incarnations_is_invalid() {
    let f = fixture().await;
    let other = fixture().await;
    for (fx, name) in [(&f, "refund"), (&other, "refund")] {
        let put = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            ..PutFunctionRequest::default()
        };
        fx.engine.put_function(&fx.admin, put).await.unwrap();
    }
    let page = page_of(&f, None).await.unwrap();
    let names = |p: &ironflowx_proto::FunctionPage| {
        p.functions
            .iter()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&page), ["charge"]);
    let rest = page_of(&f, page.next.clone()).await.unwrap();
    assert_eq!((names(&rest), rest.next), (vec!["refund".to_owned()], None));
    let foreign = page_of(&other, None).await.unwrap().next.unwrap();
    for cursor in ["not-a-token".to_owned(), foreign] {
        let err = page_of(&f, Some(cursor.clone())).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Invalid, "invalid cursor"),
            "{cursor}"
        );
    }
    f.engine.close().await;
    other.engine.close().await;
}

async fn page_of(
    fx: &Fixture,
    cursor: Option<String>,
) -> Result<ironflowx_proto::FunctionPage, OpError> {
    let req = ListFunctionsRequest {
        limit: std::num::NonZeroU32::new(1),
        cursor,
    };
    fx.engine.list_functions(&fx.admin, req).await
}

/// A listed function is the function `GetFunction` reads, every field of it, for a definition with
/// triggers and the whole policy put.
#[tokio::test]
async fn a_listed_function_is_what_get_function_reads() {
    let f = fixture().await;
    let put = PutFunctionRequest {
        name: "refund".into(),
        code: "v7".into(),
        triggers: vec!["order.refunded".into(), "order.cancelled".into()],
        max_attempts: Some(3),
        first_delay_seconds: Some(2),
        max_delay_seconds: Some(40),
        run_timeout_seconds: Some(120),
        step_timeout_seconds: Some(45),
    };
    f.engine.put_function(&f.admin, put).await.unwrap();
    let req = ironflowx_proto::GetFunctionRequest {
        name: "refund".into(),
    };
    let got = f.engine.get_function(&f.admin, req).await.unwrap();
    let req = ListFunctionsRequest::default();
    let page = f.engine.list_functions(&f.admin, req).await.unwrap();
    assert_eq!(page.functions.last(), Some(&got));
    assert_eq!(page.functions.len(), 2);
    f.engine.close().await;
}

fn read_db(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|n| n == "read.db") {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = read_db(&path)
        {
            return Some(found);
        }
    }
    None
}

/// RUN-3: a recorded output is answered byte for byte to every later call about its step: a
/// second completion of it, a begin by a later execution, and the same after the read store is
/// rebuilt from the log. Over 100 generated documents.
#[tokio::test]
async fn every_later_answer_returns_a_recorded_output_byte_for_byte() {
    use ironflowx_proto::{BeginStepResponse, CompleteStepResponse};
    let f = fixture().await;
    let mut docs = json_docs::Gen::new();
    let mut recorded = Vec::new();
    let begin = |lease: &Lease| BeginStepRequest {
        lease: lease.to_string(),
        position: 1,
        name: "s".into(),
        ..BeginStepRequest::default()
    };
    let complete = |lease: &Lease, output: &[u8]| CompleteStepRequest {
        lease: lease.to_string(),
        position: 1,
        output: Some(output.to_vec()),
    };
    for _ in 0..100 {
        let doc = docs.document().into_bytes();
        let run = f.start().await;
        let lease = f.claim(&run).await;
        let begun = f.engine.begin_step(&f.executor, begin(&lease)).await;
        assert_eq!(
            begun,
            Ok(BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            })
        );
        let output = CompleteStepResponse::Completed {
            output: doc.clone(),
        };
        let first = f
            .engine
            .complete_step(&f.executor, complete(&lease, &doc))
            .await;
        assert_eq!(
            first.as_ref(),
            Ok(&output),
            "{}",
            String::from_utf8_lossy(&doc)
        );
        let second = f
            .engine
            .complete_step(&f.executor, complete(&lease, b"0"))
            .await;
        assert_eq!(second, Ok(output));
        let release = ReleaseRunRequest {
            lease: lease.to_string(),
        };
        f.engine.release_run(&f.executor, release).await.unwrap();
        let lease = f.claim(&run).await;
        let replayed = f.engine.begin_step(&f.executor, begin(&lease)).await;
        let completed = BeginStepResponse::Completed {
            output: doc.clone(),
        };
        assert_eq!(replayed, Ok(completed));
        assert_eq!(lease.run.to_string(), run);
        // Held, so the next claim takes the next run.
        recorded.push((lease, doc));
    }
    let Fixture {
        engine,
        executor,
        clock,
        _dir: dir,
        ..
    } = f;
    engine.close().await;
    std::fs::remove_file(read_db(dir.path()).expect("a read store")).unwrap();
    let engine = Engine::open(dir.path(), clock, None).await.unwrap().engine;
    for (lease, doc) in recorded {
        let replayed = engine.begin_step(&executor, begin(&lease)).await;
        assert_eq!(replayed, Ok(BeginStepResponse::Completed { output: doc }));
    }
    engine.close().await;
}

/// A step an earlier execution left open is recorded, in the read store, as begun by the
/// execution that begins it again: that one may complete it.
#[tokio::test]
async fn a_step_begun_again_is_the_new_executions_in_the_read_store() {
    use ironflowx_proto::{BeginStepResponse, CompleteStepResponse};
    let f = fixture().await;
    let run = f.start().await;
    let first = f.claim(&run).await;
    let begin = |lease: &Lease| BeginStepRequest {
        lease: lease.to_string(),
        position: 1,
        name: "pay".into(),
        ..BeginStepRequest::default()
    };
    f.engine
        .begin_step(&f.executor, begin(&first))
        .await
        .unwrap();
    let release = ReleaseRunRequest {
        lease: first.to_string(),
    };
    f.engine.release_run(&f.executor, release).await.unwrap();
    let second = f.claim(&run).await;
    for _ in 0..2 {
        let begun = f.engine.begin_step(&f.executor, begin(&second)).await;
        assert_eq!(
            begun,
            Ok(BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            })
        );
    }
    let read = f.run(&run).await;
    assert_eq!(
        (read.execution, read.steps, read.step.as_deref()),
        (2, 1, Some("pay"))
    );
    let req = CompleteStepRequest {
        lease: second.to_string(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    let completed = f.engine.complete_step(&f.executor, req).await;
    let output = b"1".to_vec();
    assert_eq!(completed, Ok(CompleteStepResponse::Completed { output }));
    f.engine.close().await;
}

/// TEN-6 extended, D101: a run an event creates names the event, has no input, and is created by
/// the emit's key; its claim carries the event whole, as `GetEvent` reads it. A started run's claim
/// carries its input and no event.
#[tokio::test]
async fn a_run_an_event_creates_names_it_and_is_created_by_the_emits_key() {
    let f = fixture().await;
    let started = f.start().await;
    let started_claim = claim_after_fold(
        &f.engine,
        &f.admin,
        Some(&started),
        &f.executor,
        claim_req(),
    )
    .await
    .unwrap()
    .expect("the started run");
    assert_eq!(started_claim.lease.run.to_string(), started);
    assert_eq!(
        (started_claim.input.as_deref(), started_claim.event),
        (Some(b"null".as_slice()), None)
    );
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        triggers: vec!["order.placed".into()],
        ..PutFunctionRequest::default()
    };
    f.engine.put_function(&f.admin, put).await.unwrap();
    let emit = EmitRequest {
        content_type: None,
        name: "order.placed".into(),
        data: Some(br#"{"id":  12345678901234567890}"#.to_vec()),
        metadata: Some(br#"{"trace":"t-1"}"#.to_vec()),
        version: Some(3),
        idempotency_key: Some("k-1".into()),
    };
    let emitted = f.engine.emit(&f.admin, emit).await.unwrap();
    let req = GetEventRequest::EventId(emitted.event_id.to_string());
    let event = f.engine.get_event(&f.admin, req).await.unwrap();
    let claim = f
        .engine
        .claim_run(&f.executor, claim_req())
        .await
        .unwrap()
        .expect("the event's run");
    assert_eq!((claim.input, claim.event), (None, Some(event)));
    let run = f.run(&claim.lease.run.to_string()).await;
    let me = f.engine.whoami(&f.admin, WhoamiRequest {}).await.unwrap();
    assert_eq!((run.event_id, run.input), (Some(emitted.event_id), None));
    assert_eq!(
        run.created_by.to_string(),
        format!("key:{}", me.key_id.expect("a key's call"))
    );
    f.engine.close().await;
}

fn claim_req() -> ClaimRunRequest {
    ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        wait_seconds: Some(0),
        ..ClaimRunRequest::default()
    }
}

/// A start through the engine stores its input byte for byte; with a key, a repeat answers the
/// first run as a duplicate, and another function's start with it is `Conflict`; an input outside
/// event data's rules is `Invalid` and names its limit.
#[tokio::test]
async fn a_start_takes_an_input_and_a_key() {
    let f = fixture().await;
    let put = PutFunctionRequest {
        name: "refund".into(),
        code: "v1".into(),
        ..PutFunctionRequest::default()
    };
    f.engine.put_function(&f.admin, put).await.unwrap();
    let start = |function: &str, input: &[u8], key: Option<&str>| StartRunRequest {
        function: function.into(),
        input: Some(input.to_vec()),
        idempotency_key: key.map(str::to_owned),
    };
    let first = f
        .engine
        .start_run(&f.admin, start("charge", br#"{"order":  7}"#, Some("k-1")))
        .await
        .unwrap();
    assert!(!first.duplicate);
    let run = f.run(&first.run_id.to_string()).await;
    assert_eq!(run.input.as_deref(), Some(br#"{"order":  7}"#.as_slice()));
    let again = f
        .engine
        .start_run(&f.admin, start("charge", b"2", Some("k-1")))
        .await
        .unwrap();
    assert_eq!((again.run_id, again.duplicate), (first.run_id, true));
    let err = f
        .engine
        .start_run(&f.admin, start("refund", b"2", Some("k-1")))
        .await
        .unwrap_err();
    assert_eq!(
        (
            err.kind,
            err.reason.as_deref(),
            err.message.as_str(),
            err.hint.as_deref()
        ),
        (
            ErrorKind::Conflict,
            Some("idempotency_key_other_function"),
            "this key made a run of another function",
            Some("use another key"),
        )
    );
    let long = format!("\"{}\"", "a".repeat(524_288 - 1));
    let err = f
        .engine
        .start_run(&f.admin, start("charge", long.as_bytes(), None))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (ErrorKind::Invalid, "run input exceeds 524288 bytes")
    );
    // A key past its limit is refused, one at it taken, and a refusal leaves the ledger serving.
    let key = "k".repeat(257);
    let err = f
        .engine
        .start_run(&f.admin, start("charge", b"null", Some(&key)))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (
            ErrorKind::Invalid,
            "a start's idempotency key must be 1 to 256 bytes with no NUL"
        )
    );
    let taken = f
        .engine
        .start_run(&f.admin, start("charge", b"null", Some(&key[1..])))
        .await
        .unwrap();
    assert!(!taken.duplicate);
    f.engine.close().await;
}

async fn list(fx: &Fixture, req: ListRunsRequest) -> Result<ironflowx_proto::RunPage, OpError> {
    fx.engine.list_runs(&fx.admin, req).await
}

/// The Errors row and criterion: `list_runs` with an event ID that does not exist or does not
/// parse is an empty page, as is a function that does not exist; a cursor that does not decode, or
/// another incarnation's, is `Invalid`; this engine's own continues the list.
#[tokio::test]
async fn a_list_of_runs_by_what_names_nothing_is_empty_and_a_bad_cursor_is_invalid() {
    let f = fixture().await;
    let other = fixture().await;
    for fx in [&f, &other] {
        for _ in 0..2 {
            fx.start().await;
        }
    }
    let all = list(&f, ListRunsRequest::default()).await.unwrap();
    assert_eq!(all.runs.len(), 2);
    for (event_id, function) in [
        (Some("0190b5f0-0000-7000-8000-000000000999"), None),
        (Some("not-an-id"), None),
        (None, Some("refund")),
        (None, Some("not a name")),
    ] {
        let req = ListRunsRequest {
            event_id: event_id.map(str::to_owned),
            function: function.map(str::to_owned),
            ..ListRunsRequest::default()
        };
        let page = list(&f, req).await.unwrap();
        assert_eq!(
            (page.runs.len(), page.next),
            (0, None),
            "{event_id:?} {function:?}"
        );
    }
    let first = ListRunsRequest {
        limit: std::num::NonZeroU32::new(1),
        ..ListRunsRequest::default()
    };
    let next = list(&f, first.clone())
        .await
        .unwrap()
        .next
        .expect("a next page");
    let foreign = list(&other, first.clone())
        .await
        .unwrap()
        .next
        .expect("a next page");
    for cursor in ["not-a-token".to_owned(), foreign] {
        let req = ListRunsRequest {
            cursor: Some(cursor.clone()),
            ..first.clone()
        };
        let err = list(&f, req).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Invalid, "invalid cursor"),
            "{cursor}"
        );
    }
    let rest = ListRunsRequest {
        cursor: Some(next),
        ..first
    };
    let rest = list(&f, rest).await.unwrap();
    assert_eq!(rest.runs.len(), 1);
    assert_eq!(rest.runs[0].run_id, all.runs[1].run_id);
    assert_eq!(rest.next, None);
    f.engine.close().await;
    other.engine.close().await;
}

async fn claim_pair(f: &Fixture, run_id: RunId, pair: &str, lease_seconds: u32) -> Option<String> {
    let req = ClaimRunRequest {
        functions: vec![pair.into()],
        lease_seconds: Some(lease_seconds),
        wait_seconds: Some(0),
    };
    let claim = claim_after_fold(
        &f.engine,
        &f.admin,
        Some(&run_id.to_string()),
        &f.admin,
        req,
    )
    .await
    .unwrap();
    claim.map(|c| c.lease.to_string())
}

/// A list through the engine shows each field of a run as `GetRun` does, on runs whose fields
/// differ from their defaults, a failure's code and step among them, and each status filter lists
/// its own runs (Fable and Astra, review round 2).
#[tokio::test]
async fn a_list_through_the_engine_shows_every_field_and_filters_by_each_status() {
    let f = fixture().await;
    for name in ["refund", "notify", "audit"] {
        let put = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            ..PutFunctionRequest::default()
        };
        f.engine.put_function(&f.admin, put).await.unwrap();
    }
    let start = |function: &str| StartRunRequest {
        function: function.into(),
        ..StartRunRequest::default()
    };
    let begin = |lease: &str, name: &str| BeginStepRequest {
        lease: lease.into(),
        position: 1,
        name: name.into(),
        ..BeginStepRequest::default()
    };
    // "refund": failed by ten lost leases, an error that names no step.
    let lost = f.engine.start_run(&f.admin, start("refund")).await.unwrap();
    assert!(claim_pair(&f, lost.run_id, "refund@v1", 10).await.is_some());
    for n in 1..=10 {
        f.clock.step(10_000);
        let taken = claim_pair(&f, lost.run_id, "refund@v1", 10).await;
        assert_eq!(taken.is_some(), n < 10, "claim {n}");
    }
    // "notify": failed by a step asked for under another name, an error that names step 1.
    let order = f.engine.start_run(&f.admin, start("notify")).await.unwrap();
    let lease = claim_pair(&f, order.run_id, "notify@v1", 60).await.unwrap();
    f.engine
        .begin_step(&f.admin, begin(&lease, "pay"))
        .await
        .unwrap();
    let req = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    f.engine.complete_step(&f.admin, req).await.unwrap();
    f.engine
        .begin_step(&f.admin, begin(&lease, "other"))
        .await
        .unwrap();
    // "audit": failed outside any step, finally, without a code: an error of neither code nor
    // step, which a list shows as `{}`.
    let codeless = f.engine.start_run(&f.admin, start("audit")).await.unwrap();
    let lease = claim_pair(&f, codeless.run_id, "audit@v1", 60)
        .await
        .unwrap();
    let fail = FailRunRequest {
        lease,
        failed_step: None,
        code: None,
        message: Some("it broke".into()),
        final_failure: Some(true),
        retry_after_seconds: None,
    };
    f.engine.fail_run(&f.admin, fail).await.unwrap();
    // "charge": running in its second execution, one lost lease, step 1 open.
    let running = f.engine.start_run(&f.admin, start("charge")).await.unwrap();
    assert!(
        claim_pair(&f, running.run_id, "charge@v1", 10)
            .await
            .is_some()
    );
    f.clock.step(10_000);
    let lease = claim_pair(&f, running.run_id, "charge@v1", 60)
        .await
        .unwrap();
    f.engine
        .begin_step(&f.admin, begin(&lease, "pay"))
        .await
        .unwrap();
    let queued = f.engine.start_run(&f.admin, start("charge")).await.unwrap();
    for (status, expected) in [
        (
            RunStatus::Failed,
            vec![codeless.run_id, order.run_id, lost.run_id],
        ),
        (RunStatus::Running, vec![running.run_id]),
        (RunStatus::Queued, vec![queued.run_id]),
        (RunStatus::Completed, vec![]),
    ] {
        let req = ListRunsRequest {
            status: Some(status),
            ..ListRunsRequest::default()
        };
        let page = f.engine.list_runs(&f.admin, req).await.unwrap();
        let ids: Vec<_> = page.runs.iter().map(|r| r.run_id).collect();
        assert_eq!(ids, expected, "{status:?}");
    }
    let page = list(&f, ListRunsRequest::default()).await.unwrap();
    let ids: Vec<_> = page.runs.iter().map(|r| r.run_id).collect();
    let created = [
        queued.run_id,
        running.run_id,
        codeless.run_id,
        order.run_id,
        lost.run_id,
    ];
    assert_eq!(ids, created);
    for listed in &page.runs {
        let req = GetRunRequest {
            run_id: listed.run_id.to_string(),
            ..GetRunRequest::default()
        };
        let r = f.engine.get_run(&f.admin, req).await.unwrap();
        let summary = ironflowx_proto::RunSummary {
            run_id: r.run_id,
            function: r.function,
            code: r.code,
            status: r.status,
            event_id: r.event_id,
            created_at: r.created_at,
            created_by: r.created_by,
            due_at: r.due_at,
            execution: r.execution,
            lease_until: r.lease_until,
            steps: r.steps,
            step: r.step,
            lost_leases: r.lost_leases,
            error: r.error.map(|e| ironflowx_proto::ListedError {
                code: e.code,
                step: e.step,
            }),
            ended_at: r.ended_at,
            body_failures: r.body_failures,
        };
        assert_eq!(*listed, summary);
    }
    // What each run's fields hold, so a field the mapping swaps or drops is seen.
    let charge = &page.runs[1];
    assert_eq!(
        (
            charge.execution,
            charge.steps,
            charge.lost_leases,
            charge.step.as_deref()
        ),
        (2, 1, 1, Some("pay"))
    );
    let deadline = Timestamp::from_millis(f.clock.now().as_millis() + 60_000);
    assert_eq!((charge.lease_until, charge.due_at), (Some(deadline), None));
    let error = |n: usize| {
        let e = page.runs[n].error.as_ref().expect("an error");
        (
            e.code.as_deref(),
            e.step.as_ref().map(|s| (s.position, s.name.as_str())),
        )
    };
    assert_eq!(error(2), (None, None));
    assert_eq!(page.runs[2].body_failures, 1);
    assert_eq!(error(3), (Some("ironflowx.step_order"), Some((1, "pay"))));
    assert_eq!(error(4), (Some("ironflowx.executor_lost"), None));
    // The runs that have no error list none.
    let none = (page.runs[0].error.is_none(), page.runs[1].error.is_none());
    assert_eq!(none, (true, true));
    f.engine.close().await;
}

#[tokio::test]
async fn a_codeless_final_step_failure_stands_through_replay_and_rebuild() {
    use ironflowx_proto::{
        BeginStepResponse, CompleteStepResponse, FailRunResponse, FailStepResponse, RunEnd,
        RunError, StepRef,
    };

    let Fixture {
        mut engine,
        admin,
        executor,
        clock,
        _dir: dir,
        ..
    } = fixture().await;
    let run = engine
        .start_run(
            &admin,
            StartRunRequest {
                function: "charge".into(),
                ..StartRunRequest::default()
            },
        )
        .await
        .unwrap()
        .run_id;
    let get = GetRunRequest {
        run_id: run.to_string(),
        ..GetRunRequest::default()
    };
    engine.get_run(&admin, get.clone()).await.unwrap();
    let lease = engine
        .claim_run(
            &executor,
            ClaimRunRequest {
                functions: vec!["charge@v1".into()],
                wait_seconds: Some(0),
                ..ClaimRunRequest::default()
            },
        )
        .await
        .unwrap()
        .unwrap()
        .lease
        .to_string();
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        ..BeginStepRequest::default()
    };
    assert_eq!(
        engine.begin_step(&executor, begin.clone()).await.unwrap(),
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    let error = RunError {
        code: None,
        message: "payment refused".into(),
        step: Some(StepRef {
            position: 1,
            name: "pay".into(),
        }),
    };
    let expected = FailStepResponse::Failed {
        error: error.clone(),
    };
    let fail = FailStepRequest {
        lease: lease.clone(),
        position: 1,
        message: error.message.clone(),
        final_failure: true,
        ..FailStepRequest::default()
    };
    assert_eq!(engine.fail_step(&executor, fail).await.unwrap(), expected);
    let recorded = engine.get_run(&admin, get.clone()).await.unwrap();
    assert_eq!(
        (
            recorded.status,
            recorded.step.as_ref(),
            recorded.error.as_ref()
        ),
        (RunStatus::Running, None, Some(&error))
    );

    for rebuilt in [false, true] {
        if rebuilt {
            engine.close().await;
            std::fs::remove_file(read_db(dir.path()).unwrap()).unwrap();
            engine = Engine::open(dir.path(), clock.clone(), None)
                .await
                .unwrap()
                .engine;
        }
        let complete = CompleteStepRequest {
            lease: lease.clone(),
            position: 1,
            output: Some(b"2".to_vec()),
        };
        assert_eq!(
            engine.complete_step(&executor, complete).await.unwrap(),
            CompleteStepResponse::Failed {
                error: error.clone()
            }
        );
        let fail = FailStepRequest {
            lease: lease.clone(),
            position: 1,
            code: Some("replacement".into()),
            message: "a different error".into(),
            ..FailStepRequest::default()
        };
        assert_eq!(engine.fail_step(&executor, fail).await.unwrap(), expected);
        assert_eq!(
            engine.begin_step(&executor, begin.clone()).await.unwrap(),
            BeginStepResponse::Failed {
                error: error.clone()
            }
        );
        assert_eq!(engine.get_run(&admin, get.clone()).await.unwrap(), recorded);
    }

    // The terminal report must copy step 1, even after a different error became the last one.
    let begin_later = BeginStepRequest {
        lease: lease.clone(),
        position: 2,
        name: "notify".into(),
        ..BeginStepRequest::default()
    };
    assert_eq!(
        engine.begin_step(&executor, begin_later).await.unwrap(),
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        },
    );
    let report_later = FailStepRequest {
        lease: lease.clone(),
        position: 2,
        code: Some("notification".into()),
        message: "notification refused".into(),
        final_failure: true,
        ..FailStepRequest::default()
    };
    let later = RunError {
        code: report_later.code.clone(),
        message: report_later.message.clone(),
        step: Some(StepRef {
            position: 2,
            name: "notify".into(),
        }),
    };
    assert_eq!(
        engine.fail_step(&executor, report_later).await.unwrap(),
        FailStepResponse::Failed {
            error: later.clone()
        },
    );
    assert_eq!(
        engine.get_run(&admin, get.clone()).await.unwrap().error,
        Some(later)
    );
    let fail_run = FailRunRequest {
        lease,
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    let expected = FailRunResponse::Ended(RunEnd {
        run_id: run,
        status: RunStatus::Failed,
        error: Some(error.clone()),
    });
    assert_eq!(
        engine.fail_run(&executor, fail_run.clone()).await.unwrap(),
        expected
    );
    let ended = engine.get_run(&admin, get.clone()).await.unwrap();
    assert_eq!(
        (ended.status, ended.body_failures, ended.error.as_ref()),
        (RunStatus::Failed, 0, Some(&error))
    );

    let read_events = async |engine: &Engine| {
        engine
            .list_events(
                &admin,
                ListEventsRequest {
                    limit: None,
                    cursor: None,
                    name: None,
                },
            )
            .await
            .unwrap()
    };
    let page = read_events(&engine).await;
    let [event] = page.events.as_slice() else {
        panic!("one end event: {page:?}");
    };
    assert_eq!(event.name, "ironflowx.run.failed");
    let data = format!(
        r#"{{"run_id":"{run}","function":"charge","code":"v1","error":{{"message":"payment refused"}}}}"#
    );
    assert_eq!(event.data, data.as_bytes());
    engine.close().await;
    std::fs::remove_file(read_db(dir.path()).unwrap()).unwrap();
    let engine = Engine::open(dir.path(), clock, None).await.unwrap().engine;
    assert_eq!(engine.get_run(&admin, get).await.unwrap(), ended);
    assert_eq!(
        engine.fail_run(&executor, fail_run).await.unwrap(),
        expected
    );
    assert_eq!(read_events(&engine).await, page);
    engine.close().await;
}

fn fail_run_field_conflicts(lease: &str) -> [(&'static str, FailRunRequest); 4] {
    let step = FailRunRequest {
        lease: lease.to_owned(),
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    [
        (
            "final with failed_step",
            FailRunRequest {
                final_failure: Some(false),
                ..step.clone()
            },
        ),
        (
            "retry delay with failed_step",
            FailRunRequest {
                retry_after_seconds: Some(0),
                ..step.clone()
            },
        ),
        (
            "message with failed_step",
            FailRunRequest {
                message: Some(String::new()),
                ..step.clone()
            },
        ),
        (
            "code with failed_step",
            FailRunRequest {
                code: Some(String::new()),
                ..step
            },
        ),
    ]
}

#[tokio::test]
async fn fail_run_refuses_each_incompatible_field_even_when_set_to_its_default() {
    let f = fixture().await;
    let id = f.start().await;
    let lease = f.claim(&id).await.to_string();
    let before = f.run(&id).await;
    for (case, req) in fail_run_field_conflicts(&lease) {
        let err = f.engine.fail_run(&f.executor, req).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (
                ErrorKind::Invalid,
                "failed_step cannot be sent with code, message, final or retry_after_seconds"
            ),
            "{case}"
        );
        assert_eq!(f.run(&id).await, before);
    }
    let req = FailRunRequest {
        lease: lease.clone(),
        ..FailRunRequest::default()
    };
    let err = f.engine.fail_run(&f.executor, req).await.unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (ErrorKind::Invalid, "fail run needs failed_step or message")
    );
    assert_eq!(f.run(&id).await, before);
    f.engine.close().await;
}

fn fail_run_at(lease: &str, position: u32) -> FailRunRequest {
    FailRunRequest {
        lease: lease.to_owned(),
        failed_step: Some(position),
        ..FailRunRequest::default()
    }
}

async fn assert_fail_run_refuses_zero(f: &Fixture, id: &str, cx: &Call, lease: &str) {
    let before = f.run(id).await;
    let answer = f.engine.fail_run(cx, fail_run_at(lease, 0)).await;
    assert_eq!(f.run(id).await, before);
    let err = answer.expect_err("zero is an invalid step position");
    assert_eq!(
        (err.kind, err.message.as_str()),
        (ErrorKind::Invalid, "a step position is from 1")
    );
}

#[tokio::test]
async fn fail_run_refuses_zero_before_an_unknown_lease() {
    let f = fixture().await;
    let id = f.start().await;
    for lease in ["not-a-lease", "0190b5f0-0000-7000-8000-000000000999.1"] {
        assert_fail_run_refuses_zero(&f, &id, &f.executor, lease).await;
        let err = f
            .engine
            .fail_run(&f.executor, fail_run_at(lease, 1))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }
    f.engine.close().await;
}

#[tokio::test]
async fn fail_run_refuses_zero_before_a_superseded_execution() {
    let f = fixture().await;
    let id = f.start().await;
    let stale = f.claim(&id).await.to_string();
    f.clock.step(60_000);
    f.claim_as(&f.other, &id)
        .await
        .expect("a lapsed lease is taken");
    assert_fail_run_refuses_zero(&f, &id, &f.executor, &stale).await;
    let before = f.run(&id).await;
    let err = f
        .engine
        .fail_run(&f.executor, fail_run_at(&stale, 1))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.hint.as_deref()),
        (
            ErrorKind::Conflict,
            Some("this execution was superseded: stop working on this run")
        )
    );
    assert_eq!(f.run(&id).await, before);
    f.engine.close().await;
}

#[tokio::test]
async fn fail_run_refuses_zero_before_a_foreign_key() {
    let f = fixture().await;
    let id = f.start().await;
    let lease = f.claim(&id).await.to_string();
    assert_fail_run_refuses_zero(&f, &id, &f.other, &lease).await;
    let before = f.run(&id).await;
    let err = f
        .engine
        .fail_run(&f.other, fail_run_at(&lease, 1))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.hint.as_deref()),
        (ErrorKind::Conflict, Some("another key holds this lease"))
    );
    assert_eq!(f.run(&id).await, before);
    f.engine.close().await;
}

#[tokio::test]
async fn fail_run_refuses_zero_on_a_running_execution() {
    let f = fixture().await;
    let id = f.start().await;
    let lease = f.claim(&id).await.to_string();
    assert_fail_run_refuses_zero(&f, &id, &f.executor, &lease).await;
    let before = f.run(&id).await;
    let err = f
        .engine
        .fail_run(&f.executor, fail_run_at(&lease, 1))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (ErrorKind::Invalid, "step 1 has no recorded failure")
    );
    assert_eq!(f.run(&id).await, before);
    f.engine.close().await;
}

#[tokio::test]
async fn fail_run_refuses_zero_before_an_ended_execution() {
    let f = fixture().await;
    let id = f.start().await;
    let lease = f.claim(&id).await.to_string();
    let req = CompleteRunRequest {
        lease: lease.clone(),
        ..CompleteRunRequest::default()
    };
    let ended = f.engine.complete_run(&f.executor, req).await.unwrap();
    assert_fail_run_refuses_zero(&f, &id, &f.executor, &lease).await;
    let before = f.run(&id).await;
    let result = f
        .engine
        .fail_run(&f.executor, fail_run_at(&lease, 1))
        .await
        .unwrap();
    assert_eq!(result, ironflowx_proto::FailRunResponse::Ended(ended));
    assert_eq!(f.run(&id).await, before);
    f.engine.close().await;
}

#[tokio::test]
async fn a_retried_execution_only_repeats_its_retry_or_a_recorded_step_outcome() {
    use ironflowx_proto::{CompleteStepResponse, FailRunResponse, FailStepResponse};

    for step_retry in [false, true] {
        let f = fixture().await;
        let id = f.start().await;
        let lease = f.claim(&id).await.to_string();
        f.call("begin", &f.executor, &lease).await.unwrap();
        f.call("complete-step", &f.executor, &lease).await.unwrap();
        let begin = BeginStepRequest {
            lease: lease.clone(),
            position: 2,
            name: "notify".into(),
            ..BeginStepRequest::default()
        };
        assert_eq!(
            f.engine.begin_step(&f.executor, begin).await.unwrap(),
            ironflowx_proto::BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            },
        );
        let step = FailStepRequest {
            lease: lease.clone(),
            position: 2,
            message: "later".into(),
            retry_after_seconds: Some(5),
            ..FailStepRequest::default()
        };
        let body = FailRunRequest {
            lease: lease.clone(),
            message: Some("later".into()),
            retry_after_seconds: Some(5),
            ..FailRunRequest::default()
        };
        let due_at = Timestamp::from_millis(T + 5_000);
        if step_retry {
            let expected = FailStepResponse::Retry { due_at };
            assert_eq!(
                f.engine.fail_step(&f.executor, step.clone()).await.unwrap(),
                expected
            );
            assert_eq!(
                f.engine.fail_step(&f.executor, step.clone()).await.unwrap(),
                expected
            );
        } else {
            let expected = FailRunResponse::Retry { due_at };
            assert_eq!(
                f.engine.fail_run(&f.executor, body.clone()).await.unwrap(),
                expected
            );
            assert_eq!(
                f.engine.fail_run(&f.executor, body.clone()).await.unwrap(),
                expected
            );
        }
        let before = f.run(&id).await;
        assert_eq!(
            (before.status, before.step.as_deref(), before.due_at),
            (RunStatus::Queued, Some("notify"), Some(due_at))
        );
        let over = |e: OpError| {
            assert_eq!(
                (e.kind, e.hint.as_deref()),
                (ErrorKind::Conflict, Some("this execution is over"))
            );
        };
        for call in ["begin", "complete", "release", "heartbeat"] {
            over(f.call(call, &f.executor, &lease).await.unwrap_err());
        }
        let incomplete = CompleteStepRequest {
            lease: lease.clone(),
            position: 2,
            output: None,
        };
        over(
            f.engine
                .complete_step(&f.executor, incomplete)
                .await
                .unwrap_err(),
        );
        let different = FailStepRequest {
            position: 3,
            ..step.clone()
        };
        over(
            f.engine
                .fail_step(&f.executor, different)
                .await
                .unwrap_err(),
        );
        let output = b"null".to_vec();
        let first = CompleteStepRequest {
            lease: lease.clone(),
            position: 1,
            output: Some(b"2".to_vec()),
        };
        assert_eq!(
            f.engine.complete_step(&f.executor, first).await.unwrap(),
            CompleteStepResponse::Completed {
                output: output.clone()
            }
        );
        let first = FailStepRequest {
            position: 1,
            ..step.clone()
        };
        assert_eq!(
            f.engine.fail_step(&f.executor, first).await.unwrap(),
            FailStepResponse::Completed { output }
        );
        if step_retry {
            over(f.engine.fail_run(&f.executor, body).await.unwrap_err());
        } else {
            over(f.engine.fail_step(&f.executor, step).await.unwrap_err());
        }
        assert_eq!(f.run(&id).await, before);
        let failed_step = f.engine.fail_run(&f.executor, fail_run_at(&lease, 2)).await;
        if step_retry {
            over(failed_step.unwrap_err());
        } else {
            assert_eq!(failed_step.unwrap(), FailRunResponse::Retry { due_at });
        }
        assert_eq!(f.run(&id).await, before);
        f.clock.step(5_000);
        let next = f.claim(&id).await;
        assert_eq!((next.run.to_string(), next.execution), (id.clone(), 2));
        let superseded = f.call("fail", &f.executor, &lease).await.unwrap_err();
        assert_eq!(
            (superseded.kind, superseded.hint.as_deref()),
            (
                ErrorKind::Conflict,
                Some("this execution was superseded: stop working on this run")
            ),
        );
        let release = ReleaseRunRequest {
            lease: next.to_string(),
        };
        for _ in 0..2 {
            assert_eq!(
                f.engine
                    .release_run(&f.executor, release.clone())
                    .await
                    .unwrap(),
                due_at
            );
        }
        over(
            f.call("fail", &f.executor, &next.to_string())
                .await
                .unwrap_err(),
        );
        f.engine.close().await;
    }
}

/// protocol.md's lost answer (#416): a `Heartbeat` sent before a lease call's resend changes
/// nothing the resend answers, and once the lost call has ended the execution, as a retry does,
/// the heartbeat answers `Conflict` while the resend still answers what the call did.
#[tokio::test]
async fn a_heartbeat_before_a_resend_changes_nothing_it_answers() {
    use ironflowx_proto::{BeginStepResponse, CompleteStepResponse, FailStepResponse};

    let f = fixture().await;
    let id = f.start().await;
    let lease = f.claim(&id).await.to_string();

    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        timeout_seconds: Some(30),
        ..BeginStepRequest::default()
    };
    let begun = f
        .engine
        .begin_step(&f.executor, begin.clone())
        .await
        .unwrap();
    let timeout_at = Some(Timestamp::from_millis(T + 30_000));
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at
        }
    );
    f.clock.step(5_000);
    assert_eq!(
        heartbeat(&f, &lease).await,
        Ok(Timestamp::from_millis(T + 65_000))
    );
    assert_eq!(
        f.engine.begin_step(&f.executor, begin).await.unwrap(),
        begun
    );

    let complete = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(b"7".to_vec()),
    };
    let completed = CompleteStepResponse::Completed {
        output: b"7".to_vec(),
    };
    let first = f.engine.complete_step(&f.executor, complete.clone());
    assert_eq!(first.await.unwrap(), completed);
    f.clock.step(5_000);
    assert_eq!(
        heartbeat(&f, &lease).await,
        Ok(Timestamp::from_millis(T + 70_000))
    );
    let again = f.engine.complete_step(&f.executor, complete);
    assert_eq!(again.await.unwrap(), completed);

    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 2,
        name: "notify".into(),
        ..BeginStepRequest::default()
    };
    f.engine.begin_step(&f.executor, begin).await.unwrap();
    let fail = FailStepRequest {
        lease: lease.clone(),
        position: 2,
        message: "later".into(),
        retry_after_seconds: Some(5),
        ..FailStepRequest::default()
    };
    let retry = FailStepResponse::Retry {
        due_at: Timestamp::from_millis(T + 15_000),
    };
    let first = f.engine.fail_step(&f.executor, fail.clone());
    assert_eq!(first.await.unwrap(), retry);
    f.clock.step(1_000);
    let over = OpError {
        reason: None,
        kind: ErrorKind::Conflict,
        message: "the execution is over".into(),
        hint: Some("this execution is over".into()),
    };
    assert_eq!(heartbeat(&f, &lease).await, Err(over.clone()));
    let again = f.engine.fail_step(&f.executor, fail);
    assert_eq!(again.await.unwrap(), retry);

    // The calls that end an execution: each first answer, then a heartbeat, refused, then the
    // resend, which answers the same.
    f.clock.step(10_000);
    let lease = f.claim(&id).await.to_string();
    let release = ReleaseRunRequest {
        lease: lease.clone(),
    };
    let released = f.engine.release_run(&f.executor, release.clone()).await;
    let released = released.unwrap();
    assert_eq!(heartbeat(&f, &lease).await, Err(over.clone()));
    let again = f.engine.release_run(&f.executor, release).await;
    assert_eq!(again.unwrap(), released);

    let lease = f.claim(&id).await.to_string();
    let body = FailRunRequest {
        lease: lease.clone(),
        message: Some("later".into()),
        retry_after_seconds: Some(5),
        ..FailRunRequest::default()
    };
    let retried = f.engine.fail_run(&f.executor, body.clone()).await.unwrap();
    assert_eq!(heartbeat(&f, &lease).await, Err(over.clone()));
    let again = f.engine.fail_run(&f.executor, body).await;
    assert_eq!(again.unwrap(), retried);

    f.clock.step(10_000);
    let lease = f.claim(&id).await.to_string();
    for (position, name) in [(1, "pay"), (2, "notify")] {
        let begin = BeginStepRequest {
            lease: lease.clone(),
            position,
            name: name.into(),
            ..BeginStepRequest::default()
        };
        f.engine.begin_step(&f.executor, begin).await.unwrap();
    }
    let complete = CompleteStepRequest {
        lease: lease.clone(),
        position: 2,
        output: None,
    };
    f.engine.complete_step(&f.executor, complete).await.unwrap();
    // A sleep's resend answers `Conflict`, as its execution is over, with a heartbeat between or
    // without.
    let sleep = BeginStepRequest {
        lease: lease.clone(),
        position: 3,
        name: "wait".into(),
        sleep_seconds: Some(10),
        ..BeginStepRequest::default()
    };
    let slept = f.engine.begin_step(&f.executor, sleep.clone()).await;
    let due_at = Timestamp::from_millis(T + 41_000);
    assert_eq!(slept.unwrap(), BeginStepResponse::Sleeping { due_at });
    assert_eq!(heartbeat(&f, &lease).await, Err(over.clone()));
    let again = f.engine.begin_step(&f.executor, sleep).await;
    assert_eq!(again, Err(over.clone()));

    f.clock.step(10_000);
    let lease = f.claim(&id).await.to_string();
    for (position, name) in [(1, "pay"), (2, "notify"), (3, "wait")] {
        let begin = BeginStepRequest {
            lease: lease.clone(),
            position,
            name: name.into(),
            ..BeginStepRequest::default()
        };
        f.engine.begin_step(&f.executor, begin).await.unwrap();
    }
    let done = CompleteRunRequest {
        lease: lease.clone(),
        steps: 3,
        output: None,
    };
    let completed = f.engine.complete_run(&f.executor, done.clone()).await;
    let completed = completed.unwrap();
    assert_eq!(heartbeat(&f, &lease).await, Err(over.clone()));
    let again = f.engine.complete_run(&f.executor, done).await;
    assert_eq!(again.unwrap(), completed);
    f.engine.close().await;
}

/// The one result of a heartbeat naming `lease` alone.
async fn heartbeat(f: &Fixture, lease: &str) -> Result<Timestamp, OpError> {
    let req = HeartbeatRequest {
        leases: vec![lease.to_owned()],
    };
    let mut renewed = f.engine.heartbeat(&f.executor, req).await.unwrap();
    renewed.results.pop().unwrap()
}

#[tokio::test]
async fn ending_with_a_recorded_step_failure_resets_lost_leases() {
    use ironflowx_proto::{FailRunResponse, FailStepResponse};

    let f = fixture().await;
    let id = f.start().await;
    let lease = f.claim(&id).await.to_string();
    f.call("begin", &f.executor, &lease).await.unwrap();
    let req = FailStepRequest {
        lease,
        position: 1,
        message: "payment refused".into(),
        final_failure: true,
        ..FailStepRequest::default()
    };
    let FailStepResponse::Failed { error } = f.engine.fail_step(&f.executor, req).await.unwrap()
    else {
        panic!("a recorded failure");
    };
    f.clock.step(61_000);
    let lease = f.claim_as(&f.other, &id).await.unwrap();
    let before = f.run(&id).await;
    assert_eq!((before.execution, before.lost_leases), (2, 1));

    let req = FailRunRequest {
        lease: lease.to_string(),
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    let expected = ironflowx_proto::RunEnd {
        run_id: lease.run,
        status: RunStatus::Failed,
        error: Some(error),
    };
    assert_eq!(
        f.engine.fail_run(&f.other, req).await.unwrap(),
        FailRunResponse::Ended(expected.clone())
    );
    let after = f.run(&id).await;
    assert_eq!(
        (
            after.status,
            after.error,
            after.lost_leases,
            after.body_failures
        ),
        (expected.status, expected.error, 0, 0)
    );
    f.engine.close().await;
}

#[tokio::test]
async fn a_step_failure_requires_the_current_begin_and_renews_once() {
    use ironflowx_proto::{BeginStepResponse, FailStepResponse, RunError, StepRef};

    let f = fixture().await;
    let id = f.start().await;
    let first = f.claim(&id).await.to_string();
    f.call("begin", &f.executor, &first).await.unwrap();
    f.clock.step(60_000);

    let taken = f.claim_as(&f.other, &id).await.unwrap();
    assert_eq!((taken.run.to_string(), taken.execution), (id.clone(), 2));
    let lease = taken.to_string();
    let before = f.run(&id).await;
    let failed = FailStepRequest {
        lease: lease.clone(),
        position: 1,
        message: "payment refused".into(),
        final_failure: true,
        ..FailStepRequest::default()
    };
    let err = f
        .engine
        .fail_step(&f.other, failed.clone())
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.message.as_str()),
        (ErrorKind::Invalid, "step 1 is not open in this execution"),
    );
    assert_eq!(f.run(&id).await, before);

    let begin = BeginStepRequest {
        lease,
        position: 1,
        name: "pay".into(),
        ..BeginStepRequest::default()
    };
    assert_eq!(
        f.engine.begin_step(&f.other, begin).await.unwrap(),
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        },
    );
    let began = f.run(&id).await;
    assert_eq!(began.lease_until, Some(Timestamp::from_millis(T + 120_000)));
    f.clock.step(321);
    let expected = FailStepResponse::Failed {
        error: RunError {
            code: None,
            message: "payment refused".into(),
            step: Some(StepRef {
                position: 1,
                name: "pay".into(),
            }),
        },
    };
    assert_eq!(
        f.engine.fail_step(&f.other, failed.clone()).await.unwrap(),
        expected
    );
    let after = f.run(&id).await;
    assert_eq!(after.lease_until, Some(Timestamp::from_millis(T + 120_321)));

    f.clock.step(321);
    assert_eq!(
        f.engine.fail_step(&f.other, failed).await.unwrap(),
        expected
    );
    assert_eq!(f.run(&id).await, after);
    f.engine.close().await;
}
