//! Run timeouts at the engine and through the door. A fire ends a queued run and a held one once,
//! each with one `RunFailed` and one end event, honours its limit, and appends nothing when
//! nothing is due (TMR-4, RUN-2, TMR-3); its entries and events read `embedder:engine`, and the
//! 0.5 release's `Client` decodes a journal and an event page that hold them (TMR-8). A drain
//! refuses a fire. Overdue runs drain in batches of the limit, by run ID on a shared deadline, and
//! a batch that is not full leaves none due (TMR-2).

use std::sync::Arc;

use ironflowx_cell::ManualClock;
use ironflowx_core::{Emitter, RunId, Timestamp};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_operations::{Engine, FireError, FireLimit, Fired};
use ironflowx_proto::{
    Call, ClaimRunRequest, CompleteRunRequest, EmitBatchRequest, EmitRequest, GetRunJournalRequest,
    GetRunRequest, JournalKind, ListEventsRequest, ListRunsRequest, Operations, PutFunctionRequest,
    RunStatus, StartRunRequest,
};
use tokio::net::TcpListener;

const T: i64 = 1_800_000_000_000;
const DEADLINE: i64 = T + 60_000;
const TIMED_OUT: &str = "ironflowx.run_timed_out";

struct Ready;

impl Readiness for Ready {
    async fn ready(&self) -> Result<(), WaitingOn> {
        Ok(())
    }
}

fn engine_maker() -> Emitter {
    "embedder:engine".parse().unwrap()
}

struct Opened {
    _dir: tempfile::TempDir,
    clock: ManualClock,
    engine: Engine,
    admin: Call,
    key: String,
}

async fn open() -> Opened {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let minted = opened.minted.unwrap();
    let key = minted.expose().to_owned();
    Opened {
        _dir: dir,
        clock,
        engine: opened.engine,
        admin: Call::with_key(minted),
        key,
    }
}

async fn start(o: &Opened) -> RunId {
    let start = StartRunRequest {
        function: "charge".into(),
        ..Default::default()
    };
    o.engine.start_run(&o.admin, start).await.unwrap().run_id
}

/// A function with a 60 s run timeout and two runs of it, made at `T`: the first held by an
/// execution, whose lease it returns, the second queued.
async fn two_runs(o: &Opened) -> (RunId, String, RunId) {
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(60),
        ..Default::default()
    };
    o.engine.put_function(&o.admin, put).await.unwrap();
    let held = start(o).await;
    let claim = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(300),
        wait_seconds: Some(0),
    };
    let claim = o.engine.claim_run(&o.admin, claim).await.unwrap().unwrap();
    assert_eq!(claim.lease.run, held);
    let queued = start(o).await;
    (held, claim.lease.to_string(), queued)
}

async fn fire(o: &Opened, limit: u16) -> Fired {
    o.engine
        .fire_due(FireLimit::new(limit).unwrap())
        .await
        .unwrap()
}

async fn end_events(o: &Opened) -> Vec<ironflowx_proto::Event> {
    let list = ListEventsRequest::default();
    let page = o.engine.list_events(&o.admin, list).await.unwrap();
    assert_eq!(page.next, None);
    page.events
}

/// TMR-4 and RUN-2 on `run`: failed by its run timeout at its deadline, its journal ending it
/// once, by the engine, and one `ironflowx.run.failed` event naming it, emitted by the engine.
async fn timed_out_once(o: &Opened, run: RunId, execution: u32) {
    let read = GetRunRequest {
        run_id: run.to_string(),
    };
    let read = o.engine.get_run(&o.admin, read).await.unwrap();
    let error = read.error.unwrap();
    assert_eq!(
        (
            read.status,
            error.code.as_deref(),
            error.step,
            read.ended_at
        ),
        (
            RunStatus::Failed,
            Some(TIMED_OUT),
            None,
            Some(Timestamp::from_millis(DEADLINE))
        ),
    );
    assert_eq!(
        error.message,
        format!("the run passed its deadline, {DEADLINE} ms after the epoch")
    );
    assert_eq!(read.deadline, Some(Timestamp::from_millis(DEADLINE)));
    let journal = GetRunJournalRequest {
        run_id: run.to_string(),
        ..Default::default()
    };
    let journal = o.engine.get_run_journal(&o.admin, journal).await.unwrap();
    let ends: Vec<_> = journal
        .entries
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                JournalKind::Completed { .. } | JournalKind::Failed { .. }
            )
        })
        .collect();
    assert_eq!(ends.len(), 1, "one end of {run}");
    assert_eq!(ends[0].by, engine_maker());
    assert!(
        matches!(
            &ends[0].kind,
            JournalKind::Failed { execution: e, lost_leases: None, body_failures: 0, .. }
                if *e == execution
        ),
        "{:?}",
        ends[0].kind
    );
    let named = format!(r#""run_id":"{run}""#);
    let events: Vec<_> = end_events(o)
        .await
        .into_iter()
        .filter(|e| String::from_utf8_lossy(&e.data).contains(&named))
        .collect();
    assert_eq!(events.len(), 1, "one end event of {run}");
    assert_eq!(
        (events[0].name.as_str(), &events[0].emitted_by),
        ("ironflowx.run.failed", &engine_maker())
    );
}

#[tokio::test]
async fn a_run_timeout_ends_a_queued_run_and_a_held_one_once() {
    let o = open().await;
    let (held, lease, queued) = two_runs(&o).await;
    let deadline = Some(Timestamp::from_millis(DEADLINE));
    o.clock.set(Timestamp::from_millis(DEADLINE - 1));
    let before = end_events(&o).await.len();
    assert_eq!(
        fire(&o, 500).await,
        Fired {
            fired: 0,
            next_due: deadline
        },
        "a millisecond before the deadline"
    );
    assert_eq!(
        end_events(&o).await.len(),
        before,
        "nothing due, nothing emitted"
    );
    // Due at the deadline itself; the limit leaves the later run ID for the next fire.
    o.clock.set(Timestamp::from_millis(DEADLINE));
    assert_eq!(
        fire(&o, 1).await,
        Fired {
            fired: 1,
            next_due: deadline
        }
    );
    assert_eq!(
        fire(&o, 500).await,
        Fired {
            fired: 1,
            next_due: None
        }
    );
    o.clock.step(1_000);
    assert_eq!(
        fire(&o, 500).await,
        Fired {
            fired: 0,
            next_due: None
        }
    );
    timed_out_once(&o, held, 1).await;
    timed_out_once(&o, queued, 0).await;
    // The execution that held it fares as for any ended run: its complete answers the end, and
    // appends nothing.
    let complete = CompleteRunRequest {
        lease,
        steps: 0,
        output: None,
    };
    let end = o.engine.complete_run(&o.admin, complete).await.unwrap();
    assert_eq!(
        (end.run_id, end.status, end.error.and_then(|e| e.code)),
        (held, RunStatus::Failed, Some(TIMED_OUT.to_owned()))
    );
    timed_out_once(&o, held, 1).await;
    o.engine.close().await;
}

/// The run IDs of every `ironflowx.run.failed` event, oldest first: the order fires wrote them.
async fn failed_in_order(o: &Opened) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let list = ListEventsRequest {
            name: Some("ironflowx.run.failed".into()),
            cursor,
            ..Default::default()
        };
        let page = o.engine.list_events(&o.admin, list).await.unwrap();
        for event in &page.events {
            let data = String::from_utf8_lossy(&event.data);
            let id = data
                .strip_prefix(r#"{"run_id":""#)
                .and_then(|rest| rest.split('"').next())
                .expect("an end event names its run first");
            ids.push(id.to_owned());
        }
        cursor = page.next;
        if cursor.is_none() {
            ids.reverse();
            return ids;
        }
    }
}

/// TMR-2: 1,200 runs sharing one deadline, made by one emit of 100 events that 12 functions
/// trigger, drain in three fires of 500: 500, 500, then 200, each batch the next run IDs as text,
/// in that order. A run made a second later is not due; after the batch that is not full nothing
/// due remains, and `next_due` is ahead: that run's deadline.
#[tokio::test]
async fn twelve_hundred_overdue_runs_drain_in_three_fires_by_run_id() {
    let o = open().await;
    for i in 0..12 {
        let put = PutFunctionRequest {
            name: format!("f{i:02}"),
            code: "v1".into(),
            triggers: vec!["order.placed".into()],
            run_timeout_seconds: Some(60),
            ..Default::default()
        };
        o.engine.put_function(&o.admin, put).await.unwrap();
    }
    let item = EmitRequest {
        name: "order.placed".into(),
        data: None,
        content_type: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    let batch = EmitBatchRequest {
        items: vec![item; 100],
    };
    let emitted = o.engine.emit_batch(&o.admin, batch).await.unwrap();
    assert!(emitted.items.iter().all(Result::is_ok), "{emitted:?}");
    let mut ids = Vec::new();
    let mut cursor = None;
    loop {
        let list = ListRunsRequest {
            cursor,
            ..Default::default()
        };
        let page = o.engine.list_runs(&o.admin, list).await.unwrap();
        ids.extend(page.runs.iter().map(|r| r.run_id.to_string()));
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(ids.len(), 1_200);
    ids.sort_unstable();
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(60),
        ..Default::default()
    };
    o.engine.put_function(&o.admin, put).await.unwrap();
    o.clock.step(1_000);
    let later = start(&o).await;
    let (deadline, ahead) = (DEADLINE, Some(Timestamp::from_millis(DEADLINE + 1_000)));
    o.clock.set(Timestamp::from_millis(deadline));
    let full = Fired {
        fired: 500,
        next_due: Some(Timestamp::from_millis(deadline)),
    };
    assert_eq!(fire(&o, 500).await, full, "the first 500");
    assert_eq!(failed_in_order(&o).await, ids[..500]);
    assert_eq!(fire(&o, 500).await, full, "the next 500");
    assert_eq!(failed_in_order(&o).await, ids[..1_000]);
    let last = Fired {
        fired: 200,
        next_due: ahead,
    };
    assert_eq!(fire(&o, 500).await, last, "the other 200");
    assert_eq!(failed_in_order(&o).await, ids);
    let none = Fired {
        fired: 0,
        next_due: ahead,
    };
    assert_eq!(fire(&o, 500).await, none, "nothing due remains");
    let read = GetRunRequest {
        run_id: later.to_string(),
    };
    let read = o.engine.get_run(&o.admin, read).await.unwrap();
    assert_eq!((read.status, read.deadline), (RunStatus::Queued, ahead));
    o.engine.close().await;
}

#[tokio::test]
async fn a_fire_while_the_engine_drains_is_refused() {
    let o = open().await;
    let (_, _, _) = two_runs(&o).await;
    o.clock.set(Timestamp::from_millis(DEADLINE));
    o.engine.begin_drain();
    let refused = o.engine.fire_due(FireLimit::MAX).await;
    assert_eq!(refused, Err(FireError::Draining));
    assert_eq!(end_events(&o).await.len(), 0, "nothing fired");
    o.engine.close().await;
}

/// TMR-8: the 0.5 release's `Client` decodes a journal and an event page that hold fired entries,
/// and reads their maker as `embedder:engine`.
#[tokio::test]
async fn a_05_client_reads_fired_entries() {
    use ironflowx_proto_05::Operations as _;

    let o = open().await;
    let (held, _, queued) = two_runs(&o).await;
    o.clock.set(Timestamp::from_millis(DEADLINE));
    assert_eq!(fire(&o, 500).await.fired, 2);
    let Opened {
        engine, key, _dir, ..
    } = o;
    let engine = Arc::new(engine);
    let slot = Arc::new(Slot::starting());
    slot.open(engine.clone(), Ready);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router(slot.clone())).into_future());
    let old = ironflowx_proto_05::Client::new(&url).unwrap();
    let admin = ironflowx_proto_05::Call::with_key(ironflowx_core_05::Secret::new(key));
    for run in [held, queued] {
        let journal = ironflowx_proto_05::GetRunJournalRequest {
            run_id: run.to_string(),
            ..Default::default()
        };
        let journal = old.get_run_journal(&admin, journal).await.unwrap();
        let ends: Vec<_> = journal
            .entries
            .iter()
            .filter(|e| matches!(e.kind, ironflowx_proto_05::JournalKind::Failed { .. }))
            .collect();
        assert_eq!(ends.len(), 1, "0.5 reads one end of {run}");
        assert_eq!(ends[0].by.to_string(), "embedder:engine");
        let ironflowx_proto_05::JournalKind::Failed { error, .. } = &ends[0].kind else {
            unreachable!()
        };
        assert_eq!(error.code.as_deref(), Some(TIMED_OUT));
    }
    let page = ironflowx_proto_05::ListEventsRequest {
        name: Some("ironflowx.run.failed".into()),
        ..Default::default()
    };
    let page = old.list_events(&admin, page).await.unwrap();
    assert_eq!(page.events.len(), 2);
    assert!(
        page.events
            .iter()
            .all(|e| e.emitted_by.to_string() == "embedder:engine"),
        "{:?}",
        page.events
    );
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    slot.close();
    Arc::try_unwrap(engine).ok().unwrap().close().await;
}
