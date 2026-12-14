//! A later open cancelled inside its ledger's recovery (TEN-9). Its own test binary, since the
//! fault hook is process-wide.

use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};

use ironflowx_authz::mint;
use ironflowx_cell::{FaultPoint, ManualClock, set_fault_hook};
use ironflowx_core::{Secret, Timestamp};
use ironflowx_operations::{Engine, EngineError, Opened};
use ironflowx_proto::{Call, EmitRequest, ListEventsRequest, Operations};
use ironflowx_store::{BootstrapState, ControlPlane};

/// Once armed: tells the test that open's recovery has reached a fold, then holds it there until
/// told to go on. Disarmed by the first fold it holds.
static HOLD: Mutex<Option<(Sender<()>, Receiver<()>)>> = Mutex::new(None);

fn hold(point: FaultPoint) {
    if !matches!(point, FaultPoint::DuringOpen) {
        return;
    }
    let held = HOLD.lock().unwrap().take();
    if let Some((inside, go)) = held {
        inside.send(()).unwrap();
        let _ = go.recv();
    }
}

async fn open(root: &Path, seed: Option<&Secret>) -> Result<Opened, EngineError> {
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    Engine::open(root, clock, seed).await
}

/// The root stays locked until the recovery ends.
#[tokio::test]
async fn a_cancelled_open_holds_the_root_while_it_recovers_its_ledger() {
    set_fault_hook(hold);
    let dir = tempfile::tempdir().unwrap();
    let id = "019a9f3e-7c2b-7d41-8a3e-200000000001".parse().unwrap();
    let (key, _) = mint(id, [1; 32]);
    let cx = Call::with_key(Secret::new(key.expose().to_owned()));
    let opened = open(dir.path(), Some(&key)).await.unwrap();
    let emit = EmitRequest {
        content_type: None,
        name: "kept".into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    opened.engine.emit(&cx, emit).await.unwrap();
    opened.engine.close().await;
    let state = ControlPlane::bootstrap_state(&dir.path().join("control.db")).unwrap();
    let BootstrapState::Marked { env } = state else {
        panic!("{state:?}");
    };
    // Without its read store, the next open rebuilds it from the log: its recovery folds the
    // event, where the hook holds it.
    let at = dir.path().join("ledgers").join(env.id().to_string());
    for file in ["read.db", "read.db-wal", "read.db-shm"] {
        match std::fs::remove_file(at.join(file)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            removed => removed.unwrap(),
        }
    }
    let (inside, reached) = channel();
    let (go, wait) = channel();
    *HOLD.lock().unwrap() = Some((inside, wait));
    let root = dir.path().to_owned();
    let opening = tokio::spawn(async move { open(&root, None).await.map(drop) });
    while reached.try_recv().is_err() {
        assert!(!opening.is_finished(), "the open ended before it got there");
        tokio::task::yield_now().await;
    }
    opening.abort();
    let cancelled = opening.await.err().is_some_and(|e| e.is_cancelled());
    let recovering = open(dir.path(), None).await.err();
    // Before any assertion: a recovery left held would hang the test.
    go.send(()).unwrap();
    let opened = loop {
        match open(dir.path(), None).await {
            Err(EngineError::Locked) => tokio::task::yield_now().await,
            opened => break opened,
        }
    };
    assert!(cancelled, "the open was not cancelled");
    let locked = matches!(recovering, Some(EngineError::Locked));
    assert!(locked, "{recovering:?}");
    let opened = opened.unwrap();
    let list = ListEventsRequest {
        limit: None,
        cursor: None,
        name: None,
    };
    let page = opened.engine.list_events(&cx, list).await.unwrap();
    let names: Vec<_> = page.events.iter().map(|e| &*e.name).collect();
    assert_eq!(names, ["kept"]);
    opened.engine.close().await;
}
