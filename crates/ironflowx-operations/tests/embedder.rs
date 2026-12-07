//! TEN-1 and TEN-6 for the embedder's own call (D121): `Engine::embedder_call` is admitted to
//! each operation as admin, with no key, and what it writes is attributed `embedder:<name>`.
//! It reaches only the environment and incarnation of the engine that made it, and a grant of any
//! other type is refused.

use std::collections::BTreeSet;
use std::path::Path;

use ironflowx_cell::ManualClock;
use ironflowx_core::{Emitter, ErrorKind, KeyOrigin, Scope, Timestamp};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, EmitBatchRequest, EmitRequest,
    ExplainRunRequest, FailRunRequest, FailRunResponse, FailStepRequest, FailStepResponse,
    GetEventRequest, GetFunctionRequest, GetRunJournalRequest, GetRunRequest, HeartbeatRequest,
    JournalKind, ListEnvironmentsRequest, ListEventsRequest, ListFunctionsRequest, ListKeysRequest,
    ListRunsRequest, OpError, Operation, Operations, PutFunctionRequest, RelabelRunRequest,
    ReleaseRunRequest, RevokeKeyRequest, RunStatus, StartRunRequest, WhoamiRequest,
};

/// The test of each operation, by its function, so a new operation fails to compile here until
/// it has one, and a removed test fails to compile too.
fn tested(op: Operation) -> fn() {
    match op {
        Operation::Emit => emit_is_attributed_to_the_embedder,
        Operation::EmitBatch => a_batch_is_attributed_to_the_embedder,
        Operation::GetEvent => get_event_reads_any_event,
        Operation::ListEvents => list_events_lists_every_event,
        Operation::Whoami => whoami_shows_every_scope_and_no_key,
        Operation::ListEnvironments => list_environments_shows_the_engines,
        Operation::CreateKey => create_key_records_the_embedder_as_creator,
        Operation::ListKeys => list_keys_lists_every_key,
        Operation::RevokeKey => revoke_key_revokes_any_key,
        Operation::PutFunction => put_function_is_attributed_to_the_embedder,
        Operation::GetFunction => get_function_reads_any_function,
        Operation::ListFunctions => list_functions_lists_every_function,
        Operation::ForkRun => a_fork_is_created_by_the_embedder,
        Operation::StartRun => a_run_started_is_created_by_the_embedder,
        Operation::GetRun => get_run_reads_any_run,
        Operation::ListRuns => list_runs_lists_every_run,
        Operation::GetRunJournal => a_journal_names_each_entrys_maker,
        Operation::ExplainRun => a_run_the_embedder_holds_is_explained_as_held_by_it,
        Operation::RelabelRun => a_relabel_is_made_by_the_embedder,
        Operation::ClaimRun => a_claim_is_held_by_the_embedder,
        Operation::BeginStep | Operation::CompleteStep => the_embedder_steps_its_own_claim,
        Operation::CompleteRun => a_run_the_embedder_completes_is_its_event,
        Operation::FailStep | Operation::FailRun => a_run_the_embedder_fails_is_its_event,
        Operation::Heartbeat => the_embedder_renews_only_its_own_lease,
        Operation::ReleaseRun => the_embedder_releases_its_own_claim,
    }
}

#[test]
fn every_operation_has_a_test() {
    // The guard is `tested`'s exhaustive match, at compile time; this only runs it.
    for op in Operation::ALL {
        let _: fn() = tested(*op);
    }
}

fn clock() -> ManualClock {
    ManualClock::new(Timestamp::from_millis(1_800_000_000_000))
}

/// An engine, its bootstrap key's call and an embedder call named `app`.
async fn open(dir: &Path) -> (Engine, Call, Call) {
    let opened = Engine::open(dir, clock(), None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    let app = opened.engine.embedder_call("app").unwrap();
    (opened.engine, admin, app)
}

fn app() -> Emitter {
    "embedder:app".parse().unwrap()
}

fn emit(name: &str) -> EmitRequest {
    EmitRequest {
        content_type: None,
        name: name.into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    }
}

async fn emitted_by(engine: &Engine, cx: &Call, event_id: String) -> Emitter {
    let req = GetEventRequest::EventId(event_id);
    engine.get_event(cx, req).await.unwrap().emitted_by
}

#[tokio::test]
async fn emit_is_attributed_to_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let sent = engine.emit(&app_call, emit("order.placed")).await.unwrap();
    let by = emitted_by(&engine, &admin, sent.event_id.to_string()).await;
    assert_eq!(by, app());
    assert_eq!(by.to_string(), "embedder:app");
}

#[tokio::test]
async fn a_batch_is_attributed_to_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let req = EmitBatchRequest {
        items: vec![emit("a"), emit("b")],
    };
    let answer = engine.emit_batch(&app_call, req).await.unwrap();
    assert_eq!(answer.items.len(), 2);
    for item in answer.items {
        let id = item.unwrap().event_id.to_string();
        assert_eq!(emitted_by(&engine, &admin, id).await, app());
    }
}

#[tokio::test]
async fn get_event_reads_any_event() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let sent = engine.emit(&admin, emit("order.placed")).await.unwrap();
    let by = emitted_by(&engine, &app_call, sent.event_id.to_string()).await;
    assert_eq!(
        by.to_string(),
        format!("key:{}", key_id(&engine, &admin).await)
    );
}

#[tokio::test]
async fn list_events_lists_every_event() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.emit(&admin, emit("a")).await.unwrap();
    engine.emit(&app_call, emit("b")).await.unwrap();
    let page = engine
        .list_events(&app_call, ListEventsRequest::default())
        .await
        .unwrap();
    let names: Vec<_> = page.events.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["b", "a"]);
    assert_eq!(page.events[0].emitted_by, app());
}

async fn key_id(engine: &Engine, cx: &Call) -> String {
    let me = engine.whoami(cx, WhoamiRequest {}).await.unwrap();
    me.key_id.expect("a key's call").to_string()
}

#[tokio::test]
async fn whoami_shows_every_scope_and_no_key() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let me = engine.whoami(&app_call, WhoamiRequest {}).await.unwrap();
    let admin_me = engine.whoami(&admin, WhoamiRequest {}).await.unwrap();
    assert_eq!(me.key_id, None);
    // Every scope: what the bootstrap key holds.
    assert_eq!(me.scopes, admin_me.scopes);
    assert_eq!(me.environment, admin_me.environment);
    assert_eq!(me.expires_at, None);
}

#[tokio::test]
async fn list_environments_shows_the_engines() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let mine = engine.list_environments(&app_call, ListEnvironmentsRequest {});
    let admins = engine.list_environments(&admin, ListEnvironmentsRequest {});
    assert_eq!(mine.await.unwrap(), admins.await.unwrap());
}

/// The embedder grants any scope and no expiry, as an admin bootstrap key does; the key names it
/// as creator, through a reopen, and works.
#[tokio::test]
async fn create_key_records_the_embedder_as_creator() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, app_call) = open(dir.path()).await;
    let every_scope = BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin, Scope::Execute]);
    let req = CreateKeyRequest {
        scopes: every_scope.clone(),
        label: Some("worker".into()),
        ..CreateKeyRequest::default()
    };
    let created = engine.create_key(&app_call, req).await.unwrap();
    let info = &created.info;
    assert_eq!(
        (info.origin, info.created_by.clone(), info.expires_at),
        (KeyOrigin::Created, Some(app()), None)
    );
    let made = Call::with_key(created.key);
    let me = engine.whoami(&made, WhoamiRequest {}).await.unwrap();
    assert_eq!(me.key_id, Some(info.key_id));
    // It holds what it was given, `execute` included.
    assert_eq!(me.scopes, info.scopes);
    assert_eq!(info.scopes, every_scope);
    let label = CreateKeyRequest {
        label: Some("a\nb".into()),
        ..CreateKeyRequest::default()
    };
    let refused = engine.create_key(&app_call, label).await.unwrap_err();
    let label_rule = "a label is at most 128 bytes, with no control character";
    assert_eq!(
        refused,
        OpError {
            reason: None,
            kind: ErrorKind::Invalid,
            message: label_rule.into(),
            hint: None,
        }
    );

    engine.close().await;
    let reopened = Engine::open(dir.path(), clock(), None).await.unwrap();
    let page = reopened.engine.list_keys(&made, ListKeysRequest::default());
    let listed = page.await.unwrap().keys;
    let key = listed.iter().find(|k| k.key_id == info.key_id).unwrap();
    assert_eq!(key.created_by, Some(app()));
}

#[tokio::test]
async fn list_keys_lists_every_key() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let page = engine.list_keys(&app_call, ListKeysRequest::default());
    let keys = page.await.unwrap().keys;
    let ids: Vec<_> = keys.iter().map(|k| k.key_id.to_string()).collect();
    assert_eq!(ids, [key_id(&engine, &admin).await]);
}

#[tokio::test]
async fn revoke_key_revokes_any_key() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let req = RevokeKeyRequest {
        key_id: key_id(&engine, &admin).await,
    };
    engine.revoke_key(&app_call, req).await.unwrap();
    let err = engine.whoami(&admin, WhoamiRequest {}).await.unwrap_err();
    let invalid = OpError {
        reason: None,
        kind: ErrorKind::Unauthenticated,
        message: "invalid API key".into(),
        hint: None,
    };
    assert_eq!(err, invalid);
    // The embedder needs no key, so revoking the last one locks it out of nothing.
    engine.emit(&app_call, emit("still.in")).await.unwrap();
}

/// A call made before a restart is admitted after it: it holds the directory's environment and
/// incarnation, not a secret.
#[tokio::test]
async fn an_embedder_call_outlives_its_engine() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _, app_call) = open(dir.path()).await;
    engine.close().await;
    let reopened = Engine::open(dir.path(), clock(), None).await.unwrap();
    reopened
        .engine
        .emit(&app_call, emit("again"))
        .await
        .unwrap();
}

/// Each refusal of an embedder call, of a grant that is not one, or of a name, as each
/// operation answers it.
#[tokio::test]
async fn another_engines_grant_or_a_foreign_one_is_refused() {
    let (dir, other_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (engine, _, _) = open(dir.path()).await;
    let (_other, _, theirs) = open(other_dir.path()).await;
    for cx in [
        theirs,
        Call::with_grant("embedder:app"),
        Call::with_grant(()),
    ] {
        let invalid = OpError {
            reason: None,
            kind: ErrorKind::Unauthenticated,
            message: "invalid grant".into(),
            hint: None,
        };
        let err = engine.whoami(&cx, WhoamiRequest {}).await.unwrap_err();
        assert_eq!(err, invalid);
        let err = engine.emit(&cx, emit("x")).await.unwrap_err();
        assert_eq!(err, invalid);
    }
    for name in ["", "a\nb", "\u{202E}", &"x".repeat(129)] {
        let refused = engine.embedder_call(name).unwrap_err();
        assert_eq!(refused.to_string(), "invalid embedder name", "{name:?}");
    }
    assert!(engine.embedder_call(&"x".repeat(128)).is_ok());
}

/// The engine's own maker, `embedder:engine`, is reserved: no embedder call can act as the
/// engine (TMR-8, D165).
#[tokio::test]
async fn no_embedder_call_may_take_the_engines_name() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, _) = open(dir.path()).await;
    let refused = engine.embedder_call("engine").unwrap_err();
    assert_eq!(refused.to_string(), "invalid embedder name");
    // Only the exact name is reserved, and a near one's writes name it as given.
    for name in ["engines", "Engine"] {
        let call = engine.embedder_call(name).unwrap();
        let sent = engine.emit(&call, emit("order.placed")).await.unwrap();
        let by = emitted_by(&engine, &admin, sent.event_id.to_string()).await;
        assert_eq!(by.to_string(), format!("embedder:{name}"));
    }
}

fn charge() -> PutFunctionRequest {
    PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        ..PutFunctionRequest::default()
    }
}

fn start() -> StartRunRequest {
    StartRunRequest {
        function: "charge".into(),
        ..StartRunRequest::default()
    }
}

fn claim() -> ClaimRunRequest {
    ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        ..ClaimRunRequest::default()
    }
}

async fn run_of(engine: &Engine, cx: &Call, run_id: String) -> ironflowx_proto::Run {
    engine
        .get_run(
            cx,
            GetRunRequest {
                run_id,
                ..GetRunRequest::default()
            },
        )
        .await
        .unwrap()
}

/// A run of "charge", started by `by` and claimed by `claimant`: its ID and lease.
async fn claimed(engine: &Engine, by: &Call, claimant: &Call) -> (String, String) {
    engine.put_function(by, charge()).await.unwrap();
    let run_id = engine.start_run(by, start()).await.unwrap().run_id;
    run_of(engine, by, run_id.to_string()).await;
    let claim = engine.claim_run(claimant, claim()).await.unwrap();
    let lease = claim.expect("a due run").lease;
    assert_eq!(lease.run, run_id);
    (run_id.to_string(), lease.to_string())
}

#[tokio::test]
async fn put_function_is_attributed_to_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _admin, app_call) = open(dir.path()).await;
    let put = engine.put_function(&app_call, charge()).await.unwrap();
    assert_eq!(put.function.put_by, app());
}

#[tokio::test]
async fn get_function_reads_any_function() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.put_function(&admin, charge()).await.unwrap();
    let req = GetFunctionRequest {
        name: "charge".into(),
    };
    let f = engine.get_function(&app_call, req).await.unwrap();
    let by = format!("key:{}", key_id(&engine, &admin).await);
    assert_eq!(f.put_by.to_string(), by);
}

#[tokio::test]
async fn list_functions_lists_every_function() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.put_function(&admin, charge()).await.unwrap();
    let page = engine
        .list_functions(&app_call, ListFunctionsRequest::default())
        .await
        .unwrap();
    let names: Vec<_> = page.functions.iter().map(|f| f.name.as_str()).collect();
    assert_eq!((names, page.next), (vec!["charge"], None));
}

/// TEN-6, extended: a run's creator comes from the call's grant.
#[tokio::test]
async fn a_run_started_is_created_by_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.put_function(&admin, charge()).await.unwrap();
    let run_id = engine.start_run(&app_call, start()).await.unwrap().run_id;
    let run = run_of(&engine, &admin, run_id.to_string()).await;
    assert_eq!(run.created_by, app());
}

#[tokio::test]
async fn get_run_reads_any_run() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.put_function(&admin, charge()).await.unwrap();
    let run_id = engine.start_run(&admin, start()).await.unwrap().run_id;
    let run = run_of(&engine, &app_call, run_id.to_string()).await;
    assert_eq!((run.run_id, run.status), (run_id, RunStatus::Queued));
}

/// TEN-6: each entry's maker is its record's verified attribution, a key or the embedder, and the
/// embedder reads a key's run's journal.
#[tokio::test]
async fn a_journal_names_each_entrys_maker() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.put_function(&admin, charge()).await.unwrap();
    let run_id = engine.start_run(&admin, start()).await.unwrap().run_id;
    let claimed = engine.claim_run(&app_call, claim()).await.unwrap();
    assert_eq!(claimed.expect("the run is due").lease.run, run_id);
    let req = GetRunJournalRequest {
        run_id: run_id.to_string(),
        ..GetRunJournalRequest::default()
    };
    let journal = engine.get_run_journal(&app_call, req).await.unwrap();
    let key = format!("key:{}", key_id(&engine, &admin).await)
        .parse()
        .unwrap();
    let makers: Vec<_> = journal.entries.iter().map(|e| (e.number, &e.by)).collect();
    assert_eq!(makers, [(1, &key), (2, &app())]);
}

/// TEN-6: the embedder may explain a run a key started, and a run the embedder claimed is
/// explained as held by the embedder.
#[tokio::test]
async fn a_run_the_embedder_holds_is_explained_as_held_by_it() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (run_id, _) = claimed(&engine, &admin, &app_call).await;
    let req = ExplainRunRequest { run_id };
    let explained = engine.explain_run(&app_call, req).await.unwrap();
    assert_eq!(
        (explained.reason.as_str(), explained.held_by),
        ("leased", Some(app()))
    );
}

/// TEN-6: a relabel's maker is its record's grant, the embedder, which may relabel a run a key
/// started and the embedder claimed; the execution it ended is in its entry.
#[tokio::test]
async fn a_relabel_is_made_by_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (run_id, _) = claimed(&engine, &admin, &app_call).await;
    let req = RelabelRunRequest {
        run_id: run_id.clone(),
        code: "v2".into(),
        if_unheld: false,
    };
    let answer = engine.relabel_run(&app_call, req).await.unwrap();
    assert_eq!(
        (answer.changed, answer.run.code.as_str(), answer.run.status),
        (true, "v2", RunStatus::Queued)
    );
    let req = GetRunJournalRequest {
        run_id,
        ..GetRunJournalRequest::default()
    };
    let last = engine.get_run_journal(&admin, req).await.unwrap().entries;
    let last = last.last().unwrap();
    assert_eq!(last.by, app());
    assert_eq!(
        last.kind,
        JournalKind::Relabelled {
            from: "v1".into(),
            to: "v2".into(),
            execution: Some(1),
        }
    );
}

#[tokio::test]
async fn list_runs_lists_every_run() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.put_function(&admin, charge()).await.unwrap();
    let by_key = engine.start_run(&admin, start()).await.unwrap().run_id;
    let by_app = engine.start_run(&app_call, start()).await.unwrap().run_id;
    let page = engine
        .list_runs(&app_call, ListRunsRequest::default())
        .await
        .unwrap();
    let listed: Vec<_> = page
        .runs
        .iter()
        .map(|r| (r.run_id, &r.created_by))
        .collect();
    let key = format!("key:{}", key_id(&engine, &admin).await)
        .parse()
        .unwrap();
    assert_eq!(listed, [(by_app, &app()), (by_key, &key)]);
    assert_eq!(page.next, None);
}

/// The fence compares attributions: the embedder holds its claim, and a key cannot use its lease.
#[tokio::test]
async fn a_claim_is_held_by_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (run_id, lease) = claimed(&engine, &admin, &app_call).await;
    let run = run_of(&engine, &admin, run_id).await;
    assert_eq!((run.status, run.execution), (RunStatus::Running, 1));
    let req = CompleteRunRequest {
        lease,
        steps: 0,
        output: None,
    };
    let err = engine.complete_run(&admin, req).await.unwrap_err();
    let held = (ErrorKind::Conflict, Some("another key holds this lease"));
    assert_eq!((err.kind, err.hint.as_deref()), held);
}

#[tokio::test]
async fn the_embedder_steps_its_own_claim() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (_, lease) = claimed(&engine, &admin, &app_call).await;
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "reserve".into(),
        ..BeginStepRequest::default()
    };
    let begun = engine.begin_step(&app_call, begin).await.unwrap();
    let run = BeginStepResponse::Run {
        attempt: 1,
        timeout_at: None,
    };
    assert_eq!(begun, run);
    let req = CompleteStepRequest {
        lease,
        position: 1,
        output: Some(b"1".to_vec()),
    };
    let done = engine.complete_step(&app_call, req).await.unwrap();
    let output = b"1".to_vec();
    assert_eq!(done, CompleteStepResponse::Completed { output });
}

/// TEN-6, extended: a run's end event names the embedder that completed it.
#[tokio::test]
async fn a_run_the_embedder_completes_is_its_event() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (run_id, lease) = claimed(&engine, &admin, &app_call).await;
    let req = CompleteRunRequest {
        lease,
        steps: 0,
        output: None,
    };
    let end = engine.complete_run(&app_call, req).await.unwrap();
    assert_eq!(
        (end.run_id.to_string(), end.status),
        (run_id, RunStatus::Completed)
    );
    let page = engine
        .list_events(&admin, ListEventsRequest::default())
        .await
        .unwrap();
    let [event] = page.events.as_slice() else {
        panic!("one event: {:?}", page.events);
    };
    assert_eq!(
        (event.name.as_str(), &event.emitted_by),
        ("ironflowx.run.completed", &app())
    );
}

/// TEN-6 extended: a run an embedder's emit creates is created by the embedder, and so are those
/// of a batch it emits.
#[tokio::test]
async fn a_run_an_embedders_emit_creates_is_created_by_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let put = PutFunctionRequest {
        triggers: vec!["order.placed".into()],
        ..charge()
    };
    engine.put_function(&admin, put).await.unwrap();
    let sent = engine.emit(&app_call, emit("order.placed")).await.unwrap();
    let batch = EmitBatchRequest {
        items: vec![emit("order.placed")],
    };
    let batched = engine.emit_batch(&app_call, batch).await.unwrap();
    let batched = batched.items[0].as_ref().unwrap().event_id;
    let executor = admin_executor(&engine, &admin).await;
    for event_id in [sent.event_id, batched] {
        let claim = engine.claim_run(&executor, claim()).await;
        let claim = claim.unwrap().expect("the event's run");
        assert_eq!(claim.event.map(|e| e.event_id), Some(event_id));
        let run = run_of(&engine, &admin, claim.lease.run.to_string()).await;
        assert_eq!((run.event_id, run.created_by), (Some(event_id), app()));
    }
    engine.close().await;
}

/// A key with the `execute` scope, made by `admin`.
async fn admin_executor(engine: &Engine, admin: &Call) -> Call {
    let req = CreateKeyRequest {
        scopes: BTreeSet::from([Scope::Execute]),
        ..CreateKeyRequest::default()
    };
    Call::with_key(engine.create_key(admin, req).await.unwrap().key)
}

/// The fence compares attributions in a heartbeat too: the embedder renews its lease, and the
/// bootstrap key's heartbeat of it is refused.
#[tokio::test]
async fn the_embedder_renews_only_its_own_lease() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (run_id, lease) = claimed(&engine, &admin, &app_call).await;
    let req = || HeartbeatRequest {
        leases: vec![lease.clone()],
    };
    let renewed = engine.heartbeat(&app_call, req()).await.unwrap();
    let run = run_of(&engine, &admin, run_id).await;
    assert_eq!(renewed.results, [Ok(run.lease_until.expect("running"))]);
    let refused = engine.heartbeat(&admin, req()).await.unwrap();
    let [Err(e)] = refused.results.as_slice() else {
        panic!("one refusal: {refused:?}");
    };
    let held = (ErrorKind::Conflict, Some("another key holds this lease"));
    assert_eq!((e.kind, e.hint.as_deref()), held);
}

#[tokio::test]
async fn the_embedder_releases_its_own_claim() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (run_id, lease) = claimed(&engine, &admin, &app_call).await;
    let req = ReleaseRunRequest { lease };
    let due_at = engine.release_run(&app_call, req).await.unwrap();
    let run = run_of(&engine, &admin, run_id).await;
    assert_eq!((run.status, run.due_at), (RunStatus::Queued, Some(due_at)));
}

#[tokio::test]
async fn a_run_the_embedder_fails_is_its_event() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    let (run_id, lease) = claimed(&engine, &admin, &app_call).await;
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        ..BeginStepRequest::default()
    };
    assert_eq!(
        engine.begin_step(&app_call, begin).await.unwrap(),
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    let req = FailStepRequest {
        lease: lease.clone(),
        position: 1,
        message: "payment refused".into(),
        final_failure: true,
        ..FailStepRequest::default()
    };
    let error = ironflowx_proto::RunError {
        code: None,
        message: "payment refused".into(),
        step: Some(ironflowx_proto::StepRef {
            position: 1,
            name: "pay".into(),
        }),
    };
    assert_eq!(
        engine.fail_step(&app_call, req).await.unwrap(),
        FailStepResponse::Failed {
            error: error.clone()
        }
    );
    let req = FailRunRequest {
        lease,
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    let end = engine.fail_run(&app_call, req).await.unwrap();
    assert_eq!(
        end,
        FailRunResponse::Ended(ironflowx_proto::RunEnd {
            run_id: run_id.parse().unwrap(),
            status: RunStatus::Failed,
            error: Some(error),
        })
    );
    let page = engine
        .list_events(&admin, ListEventsRequest::default())
        .await
        .unwrap();
    let [event] = page.events.as_slice() else {
        panic!("one event: {:?}", page.events);
    };
    assert_eq!(
        (event.name.as_str(), &event.emitted_by),
        ("ironflowx.run.failed", &app())
    );
}

#[tokio::test]
async fn a_fork_is_created_by_the_embedder() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, admin, app_call) = open(dir.path()).await;
    engine.put_function(&admin, charge()).await.unwrap();
    let source = engine.start_run(&admin, start()).await.unwrap().run_id;
    let req = ironflowx_proto::ForkRunRequest {
        run_id: source.to_string(),
        from_step: 1,
        code: None,
        idempotency_key: None,
    };
    let fork = engine.fork_run(&app_call, req).await.unwrap();
    assert_eq!(
        run_of(&engine, &admin, fork.run_id.to_string())
            .await
            .created_by,
        app()
    );
}
