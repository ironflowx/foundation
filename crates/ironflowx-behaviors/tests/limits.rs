//! RUN-12 at the Engine and Client seams. Values outside the stated limits are refused, and
//! the same ledger still accepts and reads a write after each refusal.

use std::sync::Arc;

use ironflowx_cell::ManualClock;
use ironflowx_core::{ErrorKind, Timestamp};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, Client, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, FailRunRequest, FailRunResponse, FailStepRequest,
    FailStepResponse, GetFunctionRequest, GetRunRequest, HeartbeatRequest, OpError, Operations,
    PutFunctionRequest, Run, RunStatus, StartRunRequest, StartRunResponse,
};
use tokio::net::TcpListener;

const AT: i64 = 1_800_000_000_000;

struct Ready;

impl Readiness for Ready {
    async fn ready(&self) -> Result<(), WaitingOn> {
        Ok(())
    }
}

struct Cases<'a, O> {
    ops: &'a O,
    admin: &'a Call,
    adapter: &'static str,
    probe: usize,
}

impl<O: Operations> Cases<'_, O> {
    async fn refused<T>(&mut self, result: Result<T, OpError>, field: &str, kind: ErrorKind) {
        let actual = result.err().map(|error| error.kind);
        assert_eq!(
            actual,
            Some(kind),
            "{}: {field} outside the limit",
            self.adapter
        );
        self.probe += 1;
        let put = PutFunctionRequest {
            name: "_serving".into(),
            code: format!("probe-{}", self.probe),
            ..Default::default()
        };
        let name = put.name.clone();
        let written = self.ops.put_function(self.admin, put).await.unwrap();
        assert!(
            written.changed,
            "{}: a write after refusing {field}",
            self.adapter
        );
        let read = self
            .ops
            .get_function(self.admin, GetFunctionRequest { name })
            .await;
        assert_eq!(
            read.unwrap(),
            written.function,
            "{}: a read after refusing {field}",
            self.adapter
        );
    }

    async fn get(&self, started: &StartRunResponse) -> Run {
        self.ops
            .get_run(
                self.admin,
                GetRunRequest {
                    run_id: started.run_id.to_string(),
                    ..GetRunRequest::default()
                },
            )
            .await
            .unwrap()
    }

    async fn claim(&self, request: ClaimRunRequest) -> Claim {
        self.ops
            .claim_run(self.admin, request)
            .await
            .unwrap()
            .expect("a due run")
    }
}

fn json(bytes: usize) -> Vec<u8> {
    format!("\"{}\"", "x".repeat(bytes - 2)).into_bytes()
}

async fn put_limits<O: Operations>(cases: &mut Cases<'_, O>) {
    let base = PutFunctionRequest {
        name: "charge".into(),
        code: "v".repeat(128),
        ..Default::default()
    };
    macro_rules! edge {
        ($field:ident, $max:expr, $excess:expr) => {{
            let excess = PutFunctionRequest {
                $field: $excess,
                ..base.clone()
            };
            let error = cases.ops.put_function(cases.admin, excess).await;
            cases
                .refused(
                    error,
                    concat!("PutFunction.", stringify!($field)),
                    ErrorKind::Invalid,
                )
                .await;
            let max = $max;
            let edge = PutFunctionRequest {
                $field: max.clone(),
                ..base.clone()
            };
            let stored = cases.ops.put_function(cases.admin, edge).await.unwrap();
            assert_eq!(
                stored.function.$field,
                max,
                "{}: PutFunction.{}",
                cases.adapter,
                stringify!($field)
            );
        }};
    }
    edge!(name, "f".repeat(128), "f".repeat(129));
    edge!(code, "v".repeat(128), "v".repeat(129));
    let triggers = |count| (0..count).map(|n| format!("e.n{n:02}")).collect::<Vec<_>>();
    edge!(triggers, triggers(10), triggers(11));
    edge!(triggers, vec!["e".repeat(256)], vec!["e".repeat(257)]);
    edge!(max_attempts, Some(100), Some(101));
    edge!(first_delay_seconds, Some(3_600), Some(3_601));
    edge!(max_delay_seconds, Some(86_400), Some(86_401));
}

async fn start_limits<O: Operations>(cases: &mut Cases<'_, O>) {
    let base = StartRunRequest {
        function: "f".repeat(128),
        ..Default::default()
    };
    let excess = StartRunRequest {
        function: "f".repeat(129),
        ..base.clone()
    };
    let error = cases.ops.start_run(cases.admin, excess).await;
    cases
        .refused(error, "StartRun.function", ErrorKind::NotFound)
        .await;
    let excess = StartRunRequest {
        idempotency_key: Some("k".repeat(257)),
        ..base.clone()
    };
    let error = cases.ops.start_run(cases.admin, excess).await;
    cases
        .refused(error, "StartRun.idempotency_key", ErrorKind::Invalid)
        .await;
    let request = StartRunRequest {
        idempotency_key: Some("k".repeat(256)),
        ..base.clone()
    };
    let first = cases
        .ops
        .start_run(cases.admin, request.clone())
        .await
        .unwrap();
    assert!(!first.duplicate);
    assert_eq!(cases.get(&first).await.function, base.function);
    let repeat = cases.ops.start_run(cases.admin, request).await.unwrap();
    assert_eq!(
        repeat,
        StartRunResponse {
            run_id: first.run_id,
            duplicate: true
        }
    );

    let excess = StartRunRequest {
        input: Some(json(524_289)),
        ..base.clone()
    };
    let error = cases.ops.start_run(cases.admin, excess).await;
    cases
        .refused(error, "StartRun.input", ErrorKind::Invalid)
        .await;
    let input = json(524_288);
    let request = StartRunRequest {
        input: Some(input.clone()),
        ..base
    };
    let started = cases.ops.start_run(cases.admin, request).await.unwrap();
    assert_eq!(cases.get(&started).await.input, Some(input));
}

async fn claim_limits<O: Operations>(cases: &mut Cases<'_, O>) -> Claim {
    let base = ClaimRunRequest {
        functions: vec![format!("{}@{}", "f".repeat(128), "v".repeat(128))],
        wait_seconds: Some(0),
        ..Default::default()
    };
    for (field, pair) in [
        (
            "ClaimRun.pair_name",
            format!("{}@{}", "f".repeat(129), "v".repeat(128)),
        ),
        (
            "ClaimRun.pair_code",
            format!("{}@{}", "f".repeat(128), "v".repeat(129)),
        ),
    ] {
        let request = ClaimRunRequest {
            functions: vec![pair],
            ..base.clone()
        };
        let answer = cases.ops.claim_run(cases.admin, request).await;
        cases.refused(answer, field, ErrorKind::Invalid).await;
    }
    let mut pairs: Vec<_> = (0..99).map(|n| format!("none{n}@v1")).collect();
    pairs.push(base.functions[0].clone());
    let mut excess = pairs.clone();
    excess.push("another@v1".into());
    let request = ClaimRunRequest {
        functions: excess,
        ..base.clone()
    };
    let error = cases.ops.claim_run(cases.admin, request).await;
    cases
        .refused(error, "ClaimRun.functions", ErrorKind::Invalid)
        .await;
    let request = ClaimRunRequest {
        lease_seconds: Some(901),
        ..base.clone()
    };
    let error = cases.ops.claim_run(cases.admin, request).await;
    cases
        .refused(error, "ClaimRun.lease_seconds", ErrorKind::Invalid)
        .await;
    let request = ClaimRunRequest {
        wait_seconds: Some(21),
        ..base.clone()
    };
    let error = cases.ops.claim_run(cases.admin, request).await;
    cases
        .refused(error, "ClaimRun.wait_seconds", ErrorKind::Invalid)
        .await;
    let claimed = cases
        .claim(ClaimRunRequest {
            functions: pairs,
            lease_seconds: Some(900),
            wait_seconds: Some(20),
        })
        .await;
    assert_eq!(claimed.function, "f".repeat(128));
    assert_eq!(claimed.code, "v".repeat(128));
    assert_eq!(claimed.lease_until, Timestamp::from_millis(AT + 900_000));
    assert_eq!(claimed.renew_after_seconds, 300);
    claimed
}

async fn step_limits<O: Operations>(cases: &mut Cases<'_, O>, claim: &Claim) {
    let lease = claim.lease.to_string();
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "s".repeat(256),
        input: Some(json(65_536)),
        ..Default::default()
    };
    let request = BeginStepRequest {
        name: "s".repeat(257),
        ..begin.clone()
    };
    let error = cases.ops.begin_step(cases.admin, request).await;
    cases
        .refused(error, "BeginStep.name", ErrorKind::Invalid)
        .await;
    let request = BeginStepRequest {
        input: Some(json(65_537)),
        ..begin.clone()
    };
    let error = cases.ops.begin_step(cases.admin, request).await;
    cases
        .refused(error, "BeginStep.input", ErrorKind::Invalid)
        .await;
    assert_eq!(
        cases.ops.begin_step(cases.admin, begin).await.unwrap(),
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    let output = json(524_288);
    let request = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(json(524_289)),
    };
    let error = cases.ops.complete_step(cases.admin, request).await;
    cases
        .refused(error, "CompleteStep.output", ErrorKind::Invalid)
        .await;
    let request = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(output.clone()),
    };
    assert_eq!(
        cases.ops.complete_step(cases.admin, request).await.unwrap(),
        CompleteStepResponse::Completed {
            output: output.clone()
        }
    );
    let request = CompleteRunRequest {
        lease: lease.clone(),
        steps: 1,
        output: Some(json(524_289)),
    };
    let error = cases.ops.complete_run(cases.admin, request).await;
    cases
        .refused(error, "CompleteRun.output", ErrorKind::Invalid)
        .await;
    let request = CompleteRunRequest {
        lease,
        steps: 1,
        output: Some(output.clone()),
    };
    let ended = cases.ops.complete_run(cases.admin, request).await.unwrap();
    assert_eq!(
        (ended.run_id, ended.status, ended.error),
        (claim.lease.run, RunStatus::Completed, None)
    );
    let get = GetRunRequest {
        run_id: ended.run_id.to_string(),
        ..GetRunRequest::default()
    };
    assert_eq!(
        cases.ops.get_run(cases.admin, get).await.unwrap().output,
        Some(output)
    );
}

async fn report_limits<O: Operations>(cases: &mut Cases<'_, O>) {
    let request = ClaimRunRequest {
        functions: vec![format!("{}@{}", "f".repeat(128), "v".repeat(128))],
        wait_seconds: Some(0),
        ..Default::default()
    };
    let claim = cases.claim(request).await;
    let lease = claim.lease.to_string();
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "send".into(),
        ..Default::default()
    };
    cases.ops.begin_step(cases.admin, begin).await.unwrap();

    let step = FailStepRequest {
        lease: lease.clone(),
        position: 1,
        code: Some("c".repeat(128)),
        message: "m".repeat(8_192),
        retry_after_seconds: Some(86_400),
        ..Default::default()
    };
    // Both operations use the same bounds. Check the step and body use each bound independently.
    let body = FailRunRequest {
        lease,
        code: step.code.clone(),
        message: Some(step.message.clone()),
        retry_after_seconds: step.retry_after_seconds,
        ..Default::default()
    };
    macro_rules! excess {
        ($method:ident, $base:ident, $field:ident, $value:expr) => {{
            let mut request = $base.clone();
            request.$field = $value;
            let error = cases.ops.$method(cases.admin, request).await;
            cases
                .refused(
                    error,
                    concat!(stringify!($method), ".", stringify!($field)),
                    ErrorKind::Invalid,
                )
                .await;
        }};
    }
    excess!(fail_step, step, code, Some("c".repeat(129)));
    excess!(fail_step, step, message, "m".repeat(8_193));
    excess!(fail_step, step, retry_after_seconds, Some(86_401));
    excess!(fail_run, body, code, Some("c".repeat(129)));
    excess!(fail_run, body, message, Some("m".repeat(8_193)));
    excess!(fail_run, body, retry_after_seconds, Some(86_401));

    let due_at = Timestamp::from_millis(AT + 86_400_000);
    assert_eq!(
        cases
            .ops
            .fail_step(cases.admin, step.clone())
            .await
            .unwrap(),
        FailStepResponse::Retry { due_at }
    );
    let read = GetRunRequest {
        run_id: claim.lease.run.to_string(),
        ..GetRunRequest::default()
    };
    let error = cases
        .ops
        .get_run(cases.admin, read)
        .await
        .unwrap()
        .error
        .unwrap();
    assert_eq!((error.code, error.message), (step.code, step.message));

    let start = StartRunRequest {
        function: "f".repeat(128),
        ..Default::default()
    };
    let started = cases.ops.start_run(cases.admin, start).await.unwrap();
    cases.get(&started).await;
    let request = ClaimRunRequest {
        functions: vec![format!("{}@{}", "f".repeat(128), "v".repeat(128))],
        wait_seconds: Some(0),
        ..Default::default()
    };
    let claimed = cases.claim(request).await;
    let body = FailRunRequest {
        lease: claimed.lease.to_string(),
        ..body
    };
    assert_eq!(
        cases.ops.fail_run(cases.admin, body.clone()).await.unwrap(),
        FailRunResponse::Retry { due_at }
    );
    let error = cases.get(&started).await.error.unwrap();
    assert_eq!((error.code, Some(error.message)), (body.code, body.message));
}

async fn matrix(ops: &impl Operations, admin: &Call, adapter: &'static str) {
    let mut cases = Cases {
        ops,
        admin,
        adapter,
        probe: 0,
    };
    put_limits(&mut cases).await;
    start_limits(&mut cases).await;
    let claim = claim_limits(&mut cases).await;
    let leases = |last| {
        std::iter::once(claim.lease.to_string())
            .chain((2..=last).map(|n| format!("{}.{n}", claim.lease.run)))
            .collect()
    };
    let err = ops
        .heartbeat(
            admin,
            HeartbeatRequest {
                leases: leases(101),
            },
        )
        .await;
    cases
        .refused(err, "Heartbeat.leases", ErrorKind::Invalid)
        .await;
    let answer = ops
        .heartbeat(
            admin,
            HeartbeatRequest {
                leases: leases(100),
            },
        )
        .await
        .unwrap();
    assert_eq!(answer.results.len(), 100);
    assert_eq!(answer.results[0], Ok(claim.lease_until));
    for stale in &answer.results[1..] {
        assert_eq!(stale.as_ref().unwrap_err().kind, ErrorKind::Conflict);
    }
    step_limits(&mut cases, &claim).await;
    report_limits(&mut cases).await;
}

#[tokio::test]
async fn execution_request_limits_through_the_engine() {
    let directory = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(AT));
    let opened = Engine::open(directory.path(), clock, None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    matrix(&opened.engine, &admin, "engine").await;
    opened.engine.close().await;
}

#[tokio::test]
async fn execution_request_limits_through_the_door() {
    let directory = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(AT));
    let opened = Engine::open(directory.path(), clock, None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    let engine = Arc::new(opened.engine);
    let slot = Arc::new(Slot::starting());
    slot.open(engine.clone(), Ready);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(axum::serve(listener, router(slot.clone())).into_future());
    matrix(&client, &admin, "door").await;
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    slot.close();
    Arc::try_unwrap(engine).ok().unwrap().close().await;
}
