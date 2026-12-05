//! A ledger fault ends the timer driver with that fault (T12), whether a read meets it, its fire
//! is refused by a failed ledger, or its own fire loses its append; and a drain ends it while its
//! read waits for a fold. Its own test binary, since the fault hook is process-wide.

#[path = "support/clock.rs"]
#[allow(dead_code, reason = "this binary holds a reading and counts none")]
mod clock;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use clock::Counted;
use ironflowx_cell::{FaultPoint, ManualClock, set_fault_hook};
use ironflowx_core::Timestamp;
use ironflowx_operations::{Engine, Fault};
use ironflowx_proto::{Call, EmitRequest, Operations, PutFunctionRequest, StartRunRequest};
use tokio::sync::Notify;
use tokio::time::timeout;

/// Whether the next commit kills the writer once it has answered.
static ARMED: AtomicBool = AtomicBool::new(false);
/// Whether the next append kills the writer before it begins, so its outcome is lost.
static LOSE_APPEND: AtomicBool = AtomicBool::new(false);
/// Once set, the next commit holds the writer once it has answered, before its fold, until the
/// sender is dropped.
static HOLD_FOLD: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
/// Whether a read waiting for a fold tells `READ_WAITING`.
static TELL_READ: AtomicBool = AtomicBool::new(false);
static READ_WAITING: Notify = Notify::const_new();
/// One test at a time arms the hook.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn lose_the_writer(point: FaultPoint) {
    if point == FaultPoint::AfterAck {
        let held = HOLD_FOLD.lock().unwrap().take();
        if let Some(go) = held {
            let _ = go.recv();
        }
    }
    if point == FaultPoint::ReadWaitingForFold && TELL_READ.swap(false, Ordering::SeqCst) {
        READ_WAITING.notify_one();
    }
    let armed = match point {
        FaultPoint::AfterAck => &ARMED,
        FaultPoint::BeforeAppend => &LOSE_APPEND,
        _ => return,
    };
    if armed.swap(false, Ordering::SeqCst) {
        panic!("the writer is lost");
    }
}

/// The driver waits with nothing due; an emit commits, and the writer is lost after it answers,
/// so the ledger fails. The driver ends with the fault, the engine still open.
#[tokio::test]
async fn a_ledger_fault_ends_the_driver_with_that_fault() {
    let _alone = ALONE.lock().await;
    set_fault_hook(lose_the_writer);
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(dir.path(), clock, None).await.unwrap();
    let engine = Arc::new(opened.engine);
    let admin = Call::with_key(opened.minted.unwrap());
    let driver = tokio::spawn({
        let engine = engine.clone();
        async move { engine.drive_timers().await }
    });
    ARMED.store(true, Ordering::SeqCst);
    engine.emit(&admin, emit()).await.unwrap();
    let ended = timeout(Duration::from_secs(10), driver).await;
    assert_eq!(ended.expect("the driver ended").unwrap(), Err(Fault));
    let engine = Arc::into_inner(engine).expect("only the test holds the engine");
    engine.close().await;
}

fn emit() -> EmitRequest {
    EmitRequest {
        content_type: None,
        name: "order.placed".into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    }
}

/// The driver reads a passed deadline and is held at its comparison; an emit commits and the
/// writer is lost after it answers, so the ledger fails. Let go, the driver fires, the fire is
/// refused as unavailable, and the driver ends with the fault.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fire_a_failed_ledger_refuses_ends_the_driver_with_the_fault() {
    let _alone = ALONE.lock().await;
    set_fault_hook(lose_the_writer);
    let dir = tempfile::tempdir().unwrap();
    let manual = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let clock = Counted::new(manual.clone());
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let engine = Arc::new(opened.engine);
    let admin = Call::with_key(opened.minted.unwrap());
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(1),
        ..PutFunctionRequest::default()
    };
    engine.put_function(&admin, put).await.unwrap();
    let start = StartRunRequest {
        function: "charge".into(),
        ..StartRunRequest::default()
    };
    engine.start_run(&admin, start).await.unwrap();
    manual.step(1_000);
    // Its first wake-up reads it for the next deadline, then to compare it: the second is held.
    let (held, release) = clock.hold(clock.off_writer() + 2);
    let driver = tokio::spawn({
        let engine = engine.clone();
        async move { engine.drive_timers().await }
    });
    timeout(Duration::from_secs(10), held)
        .await
        .expect("held")
        .unwrap();
    ARMED.store(true, Ordering::SeqCst);
    engine.emit(&admin, emit()).await.unwrap();
    // The writer is lost after it answers: wait until the ledger has failed.
    let failed = timeout(Duration::from_secs(10), engine.faulted()).await;
    failed.expect("the emit's commit lost the writer");
    release.send(()).unwrap();
    let ended = timeout(Duration::from_secs(10), driver).await;
    assert_eq!(ended.expect("the driver ended").unwrap(), Err(Fault));
    let engine = Arc::into_inner(engine).expect("only the test holds the engine");
    engine.close().await;
}

/// An emit is answered and the writer held before its fold, so the driver's read of the next
/// deadline waits for that fold. A drain then ends the driver with no fault, the fold still held:
/// a driver deaf to the drain there would wait on the writer.
#[tokio::test]
async fn a_drain_ends_the_driver_while_its_read_waits_for_a_fold() {
    let _alone = ALONE.lock().await;
    set_fault_hook(lose_the_writer);
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(dir.path(), clock, None).await.unwrap();
    let engine = Arc::new(opened.engine);
    let admin = Call::with_key(opened.minted.unwrap());
    let (let_go, go) = mpsc::channel();
    *HOLD_FOLD.lock().unwrap() = Some(go);
    engine.emit(&admin, emit()).await.unwrap();
    TELL_READ.store(true, Ordering::SeqCst);
    let driver = tokio::spawn({
        let engine = engine.clone();
        async move { engine.drive_timers().await }
    });
    timeout(Duration::from_secs(10), READ_WAITING.notified())
        .await
        .expect("the driver's read waits for the fold");
    engine.begin_drain();
    let ended = timeout(Duration::from_secs(10), driver).await;
    assert_eq!(ended.expect("the driver ended").unwrap(), Ok(()));
    drop(let_go);
    let engine = Arc::into_inner(engine).expect("only the test holds the engine");
    engine.close().await;
}

/// A run's deadline has passed when the driver reads it; its fire's append is lost, so the fire's
/// outcome is unknown and the ledger fails. The driver ends with the fault.
#[tokio::test]
async fn a_fire_whose_outcome_is_lost_ends_the_driver_with_the_fault() {
    let _alone = ALONE.lock().await;
    set_fault_hook(lose_the_writer);
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let engine = Arc::new(opened.engine);
    let admin = Call::with_key(opened.minted.unwrap());
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(1),
        ..PutFunctionRequest::default()
    };
    engine.put_function(&admin, put).await.unwrap();
    let start = StartRunRequest {
        function: "charge".into(),
        ..StartRunRequest::default()
    };
    engine.start_run(&admin, start).await.unwrap();
    let driver = tokio::spawn({
        let engine = engine.clone();
        async move { engine.drive_timers().await }
    });
    LOSE_APPEND.store(true, Ordering::SeqCst);
    clock.step(1_000);
    let ended = timeout(Duration::from_secs(10), driver).await;
    assert_eq!(ended.expect("the driver ended").unwrap(), Err(Fault));
    assert!(
        !LOSE_APPEND.load(Ordering::SeqCst),
        "the fire's append was the one lost"
    );
    let engine = Arc::into_inner(engine).expect("only the test holds the engine");
    engine.close().await;
}
