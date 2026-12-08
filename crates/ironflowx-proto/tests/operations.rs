//! Fails to compile if `Operations` stops being implementable by a plain adapter, or callable
//! through a generic function.

use std::future::Future;
use std::num::NonZeroU32;
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use std::collections::BTreeSet;

use ironflowx_core::{Address, ErrorKind, KeyOrigin, Lease, Scope, Secret, Timestamp};
use ironflowx_proto::*;

#[test]
fn get_event_defaults_to_an_empty_event_id() {
    assert_eq!(
        GetEventRequest::default(),
        GetEventRequest::EventId(String::new())
    );
}

const KEY: &str =
    "ixk_0190b5f0-0000-7000-8000-000000000001_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

const ID: &str = "0190b5f0-0000-7000-8000-000000000000";

/// Fixtures for an implementation that answers immediately.
struct Fixed;

impl Fixed {
    fn emit(_req: EmitRequest) -> EmitResponse {
        EmitResponse {
            event_id: ID.parse().unwrap(),
            duplicate: false,
        }
    }

    fn emit_batch(_req: EmitBatchRequest) -> EmitBatchResponse {
        EmitBatchResponse {
            items: vec![Err(OpError {
                reason: None,
                kind: ErrorKind::Invalid,
                message: "refused".into(),
                hint: None,
            })],
        }
    }

    fn get_event(_req: GetEventRequest) -> Event {
        Event {
            content_type: None,
            event_id: ID.parse().unwrap(),
            name: "a".into(),
            data: b"null".to_vec(),
            metadata: None,
            version: 1,
            idempotency_key: None,
            time: Timestamp::from_millis(0),
            emitted_by: "embedder:test".parse().unwrap(),
        }
    }

    fn list_events(_req: ListEventsRequest) -> EventPage {
        EventPage {
            events: Vec::new(),
            next: None,
        }
    }

    fn whoami(_req: WhoamiRequest) -> Whoami {
        Whoami {
            key_id: Some(KEY[4..40].parse().unwrap()),
            scopes: BTreeSet::from([Scope::Read]),
            environment: Address::new("default", "default"),
            expires_at: None,
        }
    }

    fn list_environments(_req: ListEnvironmentsRequest) -> Vec<Environment> {
        Vec::new()
    }

    fn create_key(req: CreateKeyRequest) -> CreatedKey {
        created(req)
    }

    fn list_keys(_req: ListKeysRequest) -> KeyPage {
        KeyPage {
            keys: vec![created(CreateKeyRequest::default()).info],
            next: None,
        }
    }

    fn revoke_key(_req: RevokeKeyRequest) {}

    fn put_function(req: PutFunctionRequest) -> PutFunctionResponse {
        PutFunctionResponse {
            function: function(&req.name),
            changed: true,
        }
    }

    fn get_function(req: GetFunctionRequest) -> Function {
        function(&req.name)
    }

    fn list_functions(req: ListFunctionsRequest) -> FunctionPage {
        FunctionPage {
            functions: vec![function("charge")],
            next: req.cursor,
        }
    }

    fn fork_run(_req: ForkRunRequest) -> ForkRunResponse {
        ForkRunResponse {
            run_id: ID.parse().unwrap(),
            duplicate: false,
        }
    }

    fn start_run(_req: StartRunRequest) -> StartRunResponse {
        StartRunResponse {
            run_id: ID.parse().unwrap(),
            duplicate: false,
        }
    }

    fn get_run(req: GetRunRequest) -> Run {
        Run {
            forked_from: None,
            run_id: req.run_id.parse().unwrap(),
            function: "charge".into(),
            code: "v1".into(),
            status: RunStatus::Queued,
            input: Some(b"null".to_vec()),
            created_at: Timestamp::from_millis(0),
            created_by: "embedder:test".parse().unwrap(),
            due_at: Some(Timestamp::from_millis(0)),
            execution: 0,
            lease_until: None,
            steps: 0,
            step: None,
            lost_leases: 0,
            body_failures: 0,
            output: None,
            error: None,
            ended_at: None,
            event_id: None,
            deadline: None,
            step_deadline: None,
            journal_length: 1,
        }
    }

    fn list_runs(req: ListRunsRequest) -> RunPage {
        RunPage {
            runs: Vec::new(),
            next: req.cursor,
        }
    }

    fn relabel_run(req: RelabelRunRequest) -> RelabelRunResponse {
        RelabelRunResponse {
            run: Run {
                code: req.code,
                ..Self::get_run(GetRunRequest {
                    run_id: req.run_id,
                    ..GetRunRequest::default()
                })
            },
            changed: true,
        }
    }

    fn explain_run(req: ExplainRunRequest) -> Explanation {
        Explanation {
            run_id: req.run_id.parse().unwrap(),
            status: RunStatus::Queued,
            reason: "waiting_for_claim".into(),
            code: "v1".into(),
            since: Some(Timestamp::from_millis(0)),
            queued_because: Some("created".into()),
            function_code: None,
            leased_on_label: Some(0),
            due_at: None,
            step: None,
            attempt: None,
            max_attempts: None,
            error: None,
            execution: None,
            held_by: None,
            lease_until: None,
            step_deadline: None,
            claimable_at: None,
            lost_leases: None,
            max_lost_leases: None,
            ended_at: None,
            forked_from: None,
            deadline: None,
            next: Vec::new(),
        }
    }

    fn get_run_journal(req: GetRunJournalRequest) -> RunJournal {
        RunJournal {
            entries: Vec::new(),
            next: req.cursor,
        }
    }

    fn claim_run(_req: ClaimRunRequest) -> Option<Claim> {
        Some(Claim {
            lease: Lease {
                run: ID.parse().unwrap(),
                execution: 1,
            },
            function: "charge".into(),
            code: "v1".into(),
            input: Some(b"null".to_vec()),
            lease_until: Timestamp::from_millis(60_000),
            renew_after_seconds: 20,
            event: None,
        })
    }

    fn begin_step(_req: BeginStepRequest) -> BeginStepResponse {
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: Some(Timestamp::from_millis(30_000)),
        }
    }

    fn complete_step(req: CompleteStepRequest) -> CompleteStepResponse {
        CompleteStepResponse::Completed {
            output: req.output.unwrap_or_default(),
        }
    }

    fn complete_run(req: CompleteRunRequest) -> RunEnd {
        let lease: Lease = req.lease.parse().unwrap();
        RunEnd {
            run_id: lease.run,
            status: RunStatus::Completed,
            error: None,
        }
    }

    fn fail_step(_req: FailStepRequest) -> FailStepResponse {
        FailStepResponse::Retry {
            due_at: Timestamp::from_millis(2_000),
        }
    }

    fn fail_run(_req: FailRunRequest) -> FailRunResponse {
        FailRunResponse::Retry {
            due_at: Timestamp::from_millis(2_000),
        }
    }

    fn heartbeat(req: HeartbeatRequest) -> HeartbeatResponse {
        let renewed = |_| Ok(Timestamp::from_millis(60_000));
        HeartbeatResponse {
            results: req.leases.iter().map(renewed).collect(),
        }
    }

    fn release_run(_req: ReleaseRunRequest) -> Timestamp {
        Timestamp::from_millis(0)
    }
}

fn function(name: &str) -> Function {
    Function {
        name: name.to_owned(),
        code: "v1".into(),
        triggers: Vec::new(),
        max_attempts: None,
        first_delay_seconds: None,
        max_delay_seconds: None,
        put_at: Timestamp::from_millis(0),
        put_by: "embedder:test".parse().unwrap(),
        run_timeout_seconds: None,
        step_timeout_seconds: None,
    }
}

fn created(req: CreateKeyRequest) -> CreatedKey {
    CreatedKey {
        key: Secret::new(KEY.to_owned()),
        info: KeyInfo {
            key_id: KEY[4..40].parse().unwrap(),
            label: req.label,
            scopes: req.scopes,
            origin: KeyOrigin::Created,
            created_by: None,
            created_at: Timestamp::from_millis(0),
            expires_at: req.expires_at,
            status: KeyStatus::Active,
        },
    }
}

/// Records each call's [`Operation`], then answers as `Fixed` does.
#[derive(Default)]
struct Recording(Mutex<Vec<Operation>>);

impl Recording {
    fn record(&self, op: Operation) {
        self.0.lock().unwrap().push(op);
    }
}

macro_rules! fake_operations {
    ($(
        $service:ident {
            $($method:ident $operation:ident: $request:ty | wire::$wire_request:ident
                => $response:ty | $wire_response:ident,
                scope $scope:ident, $effect:ident;)*
        }
    )*) => {
        impl Operations for Fixed {
            $($(
                async fn $method(&self, _: &Call, req: $request) -> Result<$response, OpError> {
                    Ok(Fixed::$method(req))
                }
            )*)*
        }

        impl Operations for Recording {
            $($(
                async fn $method(&self, cx: &Call, req: $request) -> Result<$response, OpError> {
                    self.record(Operation::$operation);
                    Operations::$method(&Fixed, cx, req).await
                }
            )*)*
        }
    };
}

for_each_operation!(fake_operations);

/// Polls a future that must be ready at once; `Fixed` never awaits anything pending.
fn ready<F: Future>(f: F) -> F::Output {
    match pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("pending"),
    }
}

fn assert_send<T: Send>(t: T) -> T {
    t
}

/// A caller that knows only the trait, as the behavior steps will be. Calls each method once.
fn drive<O: Operations>(ops: &O) {
    let cx = Call::anonymous();
    let req = EmitRequest {
        content_type: None,
        name: "a".into(),
        data: Some(b"{}".to_vec()),
        metadata: None,
        version: None,
        idempotency_key: Some("k".into()),
    };

    let emitted = ready(assert_send(ops.emit(&cx, req.clone()))).unwrap();
    assert!(!emitted.duplicate);

    let batch = ready(assert_send(ops.emit_batch(
        &cx,
        EmitBatchRequest {
            items: vec![req.clone(), req],
        },
    )))
    .unwrap();
    assert_eq!(
        batch.items[0].as_ref().unwrap_err().kind,
        ErrorKind::Invalid
    );

    let event = ready(assert_send(
        ops.get_event(&cx, GetEventRequest::EventId(emitted.event_id.to_string())),
    ))
    .unwrap();
    assert_eq!(event.event_id, emitted.event_id);

    let page = ready(assert_send(ops.list_events(
        &cx,
        ListEventsRequest {
            limit: NonZeroU32::new(5),
            cursor: None,
            name: None,
        },
    )))
    .unwrap();
    assert!(page.next.is_none());

    ready(assert_send(ops.whoami(&cx, WhoamiRequest {}))).unwrap();
    let envs = ops.list_environments(&cx, ListEnvironmentsRequest {});
    ready(assert_send(envs)).unwrap();

    let key = ready(assert_send(ops.create_key(
        &cx,
        CreateKeyRequest {
            scopes: BTreeSet::new(),
            expires_at: None,
            label: Some("agent-7".into()),
            if_label_absent: false,
        },
    )))
    .unwrap();
    assert_eq!(key.info.label.as_deref(), Some("agent-7"));

    let listed = ready(assert_send(ops.list_keys(
        &cx,
        ListKeysRequest {
            limit: NonZeroU32::new(100),
            cursor: None,
            label: None,
        },
    )))
    .unwrap();
    assert_eq!(listed.keys.len(), 1);
    let revoked = ops.revoke_key(
        &cx,
        RevokeKeyRequest {
            key_id: listed.keys[0].key_id.to_string(),
        },
    );
    ready(assert_send(revoked)).unwrap();

    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        ..PutFunctionRequest::default()
    };
    let put = ready(assert_send(ops.put_function(&cx, put))).unwrap();
    assert_eq!(put.function.name, "charge");
    let got = ops.get_function(
        &cx,
        GetFunctionRequest {
            name: "charge".into(),
        },
    );
    assert_eq!(ready(assert_send(got)).unwrap().name, "charge");
    let listed = ops.list_functions(&cx, ListFunctionsRequest::default());
    assert_eq!(ready(assert_send(listed)).unwrap().functions.len(), 1);
    let forked = ops.fork_run(
        &cx,
        ForkRunRequest {
            run_id: ID.into(),
            from_step: 1,
            code: None,
            idempotency_key: None,
        },
    );
    assert!(!ready(assert_send(forked)).unwrap().duplicate);
    let started = ops.start_run(
        &cx,
        StartRunRequest {
            function: "charge".into(),
            ..StartRunRequest::default()
        },
    );
    let started = ready(assert_send(started)).unwrap();
    let run = ops.get_run(
        &cx,
        GetRunRequest {
            run_id: started.run_id.to_string(),
            ..GetRunRequest::default()
        },
    );
    assert_eq!(ready(assert_send(run)).unwrap().run_id, started.run_id);
    let runs = ops.list_runs(&cx, ListRunsRequest::default());
    assert_eq!(ready(assert_send(runs)).unwrap().runs.len(), 0);
    let journal = ops.get_run_journal(&cx, GetRunJournalRequest::default());
    assert_eq!(ready(assert_send(journal)).unwrap().entries.len(), 0);
    let explain = ExplainRunRequest {
        run_id: started.run_id.to_string(),
    };
    let explained = ready(assert_send(ops.explain_run(&cx, explain))).unwrap();
    assert_eq!(explained.run_id, started.run_id);
    let relabel = RelabelRunRequest {
        run_id: started.run_id.to_string(),
        code: "v2".into(),
        if_unheld: true,
    };
    let relabelled = ready(assert_send(ops.relabel_run(&cx, relabel))).unwrap();
    assert_eq!(relabelled.run.code, "v2");
    let claim = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        ..ClaimRunRequest::default()
    };
    let claim = ready(assert_send(ops.claim_run(&cx, claim))).unwrap();
    let lease = claim.expect("a claim").lease.to_string();
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "reserve".into(),
        ..BeginStepRequest::default()
    };
    let begun = ready(assert_send(ops.begin_step(&cx, begin))).unwrap();
    let run = BeginStepResponse::Run {
        attempt: 1,
        timeout_at: Some(Timestamp::from_millis(30_000)),
    };
    assert_eq!(begun, run);
    let complete = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    let completed = ready(assert_send(ops.complete_step(&cx, complete))).unwrap();
    assert_eq!(
        completed,
        CompleteStepResponse::Completed {
            output: b"1".to_vec()
        }
    );
    let failed = FailStepRequest {
        lease: lease.clone(),
        ..FailStepRequest::default()
    };
    let failed = ready(assert_send(ops.fail_step(&cx, failed))).unwrap();
    assert_eq!(
        failed,
        FailStepResponse::Retry {
            due_at: Timestamp::from_millis(2_000)
        }
    );
    let end = CompleteRunRequest {
        lease: lease.clone(),
        steps: 1,
        output: None,
    };
    let end = ready(assert_send(ops.complete_run(&cx, end))).unwrap();
    assert_eq!(end.run_id, started.run_id);
    let failed = FailRunRequest {
        lease: lease.clone(),
        ..FailRunRequest::default()
    };
    let failed = ready(assert_send(ops.fail_run(&cx, failed))).unwrap();
    assert_eq!(
        failed,
        FailRunResponse::Retry {
            due_at: Timestamp::from_millis(2_000)
        }
    );
    let beat = HeartbeatRequest {
        leases: vec![lease.clone()],
    };
    let beat = ready(assert_send(ops.heartbeat(&cx, beat))).unwrap();
    assert_eq!(beat.results.len(), 1);
    let release = ReleaseRunRequest { lease };
    ready(assert_send(ops.release_run(&cx, release))).unwrap();
}

/// The scope table (architecture.md, "Keys"): `whoami` needs only a valid key.
#[test]
fn each_operation_requires_its_scope() {
    let expected = [
        (Operation::Emit, Some(Scope::Write)),
        (Operation::EmitBatch, Some(Scope::Write)),
        (Operation::GetEvent, Some(Scope::Read)),
        (Operation::ListEvents, Some(Scope::Read)),
        (Operation::Whoami, None),
        (Operation::ListEnvironments, Some(Scope::Read)),
        (Operation::CreateKey, Some(Scope::Admin)),
        (Operation::ListKeys, Some(Scope::Admin)),
        (Operation::RevokeKey, Some(Scope::Admin)),
        (Operation::PutFunction, Some(Scope::Write)),
        (Operation::GetFunction, Some(Scope::Read)),
        (Operation::ListFunctions, Some(Scope::Read)),
        (Operation::ForkRun, Some(Scope::Write)),
        (Operation::StartRun, Some(Scope::Write)),
        (Operation::GetRun, Some(Scope::Read)),
        (Operation::ListRuns, Some(Scope::Read)),
        (Operation::GetRunJournal, Some(Scope::Read)),
        (Operation::ExplainRun, Some(Scope::Read)),
        (Operation::RelabelRun, Some(Scope::Write)),
        (Operation::ClaimRun, Some(Scope::Execute)),
        (Operation::BeginStep, Some(Scope::Execute)),
        (Operation::CompleteStep, Some(Scope::Execute)),
        (Operation::FailStep, Some(Scope::Execute)),
        (Operation::CompleteRun, Some(Scope::Execute)),
        (Operation::FailRun, Some(Scope::Execute)),
        (Operation::Heartbeat, Some(Scope::Execute)),
        (Operation::ReleaseRun, Some(Scope::Execute)),
    ];
    assert_eq!(
        expected.map(|(op, _)| op).as_slice(),
        Operation::ALL,
        "one scope expectation per operation",
    );
    for (op, scope) in expected {
        assert_eq!(required_scope(op), scope, "{op:?}");
    }
}

/// Each method of the trait is one operation (SRV-2).
#[test]
fn one_call_of_each_method_is_all_the_operations() {
    let ops = Recording::default();
    drive(&ops);
    assert_eq!(ops.0.into_inner().unwrap(), Operation::ALL);
}

#[test]
fn a_created_key_prints_no_key() {
    let shown = format!(
        "{:?}",
        created(CreateKeyRequest {
            scopes: BTreeSet::new(),
            expires_at: None,
            label: None,
            if_label_absent: false,
        })
    );
    assert!(!shown.contains(&KEY[41..]), "{shown}");
    assert!(shown.contains("CreatedKey"), "{shown}");
}

#[test]
fn an_op_error_is_a_std_error_and_a_call_prints_no_field() {
    let boxed: Box<dyn std::error::Error + Send + Sync> = Box::new(OpError {
        reason: None,
        kind: ErrorKind::NotFound,
        message: "event not found".into(),
        hint: None,
    });
    assert_eq!(boxed.to_string(), "NotFound: event not found");
    assert_eq!(format!("{:?}", Call::anonymous()), "Call { .. }");
}

#[test]
fn a_generic_caller_drives_any_adapter() {
    drive(&Fixed);
}

/// `Call` keeps the auto traits it had before it could hold a grant (D121): a caller may move it
/// across threads and across `catch_unwind`.
#[test]
fn a_call_keeps_its_auto_traits() {
    fn held<T: Send + Sync + Unpin + std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
    held::<Call>();
}
