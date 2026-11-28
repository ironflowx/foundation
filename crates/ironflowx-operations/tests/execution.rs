//! Execution operations through the engine: the fence on every call that names a lease, and a
//! run's end with its event.

use std::collections::BTreeSet;

use ironflowx_cell::ManualClock;
use ironflowx_core::{ErrorKind, Lease, Scope, Timestamp};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, Call, ClaimRunRequest, CompleteRunRequest, CompleteStepRequest,
    CreateKeyRequest, EmitRequest, GetEventRequest, GetRunRequest, ListEventsRequest,
    ListFunctionsRequest, OpError, Operations, PutFunctionRequest, Run, RunStatus, StartRunRequest,
    WhoamiRequest,
};

const T: i64 = 1_800_000_000_000;

struct Fixture {
    engine: Engine,
    admin: Call,
    executor: Call,
    other: Call,
    _dir: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let opened = Engine::open(dir.path(), clock, None).await.unwrap();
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
        _dir: dir,
    }
}

impl Fixture {
    async fn start(&self) -> String {
        let req = StartRunRequest {
            function: "charge".into(),
        };
        let started = self.engine.start_run(&self.admin, req).await.unwrap();
        started.run_id.to_string()
    }

    async fn claim(&self) -> Lease {
        let req = ClaimRunRequest {
            functions: vec!["charge@v1".into()],
            ..ClaimRunRequest::default()
        };
        let claim = self.engine.claim_run(&self.executor, req).await.unwrap();
        claim.expect("a due run").lease
    }

    async fn run(&self, run_id: &str) -> Run {
        let req = GetRunRequest {
            run_id: run_id.to_owned(),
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
            "complete" => {
                let req = CompleteRunRequest {
                    lease,
                    steps: 1,
                    output: None,
                };
                self.engine.complete_run(cx, req).await.map(drop)
            }
            _ => unreachable!(),
        }
    }
}

/// RUN-1: every call that names a lease meets the fence, in its order, and a refused one changes
/// nothing a client can read.
#[tokio::test]
async fn the_fence_holds_every_call_that_names_a_lease() {
    let f = fixture().await;
    let run_id = f.start().await;
    let lease = f.claim().await;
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
    for call in ["begin", "complete-step", "complete"] {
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
    f.engine.close().await;
}

/// RUN-2, TEN-6: a run's end is `ironflowx.run.completed`, emitted as the key that completed it,
/// naming the run, its function and code label, and no output.
#[tokio::test]
async fn a_completed_run_is_an_event_of_its_executor() {
    let f = fixture().await;
    let run_id = f.start().await;
    let lease = f.claim().await;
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
    f.engine.close().await;
}

/// A start answers its run, queued, due at once, with a `null` input and no duplicate; an unknown
/// function, to start or to read, or run, is `NotFound`.
#[tokio::test]
async fn a_started_run_reads_back_queued() {
    let f = fixture().await;
    let req = StartRunRequest {
        function: "charge".into(),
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
        let req = GetRunRequest { run_id: id.into() };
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

/// TEN-6 extended, D101: a run an event creates names the event, has no input, and is created by
/// the emit's key; its claim carries the event whole, as `GetEvent` reads it. A started run's claim
/// carries its input and no event.
#[tokio::test]
async fn a_run_an_event_creates_names_it_and_is_created_by_the_emits_key() {
    let f = fixture().await;
    let started = f.start().await;
    let started_claim = f
        .engine
        .claim_run(&f.executor, claim_req())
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
        name: "order.placed".into(),
        data: Some(br#"{"id":  12345678901234567890}"#.to_vec()),
        metadata: Some(br#"{"trace":"t-1"}"#.to_vec()),
        version: Some(3),
        idempotency_key: Some("k-1".into()),
    };
    let emitted = f.engine.emit(&f.admin, emit).await.unwrap();
    let req = GetEventRequest {
        event_id: emitted.event_id.to_string(),
    };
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
