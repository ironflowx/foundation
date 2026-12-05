//! A ledger fault ends the timer driver with that fault (T12), whether a read meets it or the
//! driver's own fire loses its append. Its own test binary, since the fault hook is process-wide.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ironflowx_cell::{FaultPoint, ManualClock, set_fault_hook};
use ironflowx_core::Timestamp;
use ironflowx_operations::{Engine, Fault};
use ironflowx_proto::{Call, EmitRequest, Operations};
use tokio::time::timeout;

/// Whether the next commit kills the writer once it has answered.
static ARMED: AtomicBool = AtomicBool::new(false);
/// Whether the next append kills the writer before it begins, so its outcome is lost.
static LOSE_APPEND: AtomicBool = AtomicBool::new(false);
/// One test at a time arms the hook.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn lose_the_writer(point: FaultPoint) {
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
    let emit = EmitRequest {
        content_type: None,
        name: "order.placed".into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    engine.emit(&admin, emit).await.unwrap();
    let ended = timeout(Duration::from_secs(10), driver).await;
    assert_eq!(ended.expect("the driver ended").unwrap(), Err(Fault));
    let engine = Arc::into_inner(engine).expect("only the test holds the engine");
    engine.close().await;
}

/// A run's deadline has passed when the driver reads it; its fire's append is lost, so the fire's
/// outcome is unknown and the ledger fails. The driver ends with the fault.
#[tokio::test]
async fn a_fire_whose_outcome_is_lost_ends_the_driver_with_the_fault() {
    use ironflowx_proto::{PutFunctionRequest, StartRunRequest};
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
