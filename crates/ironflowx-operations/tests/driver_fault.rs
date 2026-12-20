//! A ledger fault ends the timer driver with that fault (T12), whether a read meets it, its fire
//! is refused by a failed ledger, or its own fire loses its append; a drain ends it while its
//! read waits for a fold; and after a full batch, its next read begins at once, with the writer
//! held before that batch's fold. Its own test binary, since the fault hook is process-wide.

#[path = "support/clock.rs"]
#[allow(dead_code, reason = "this binary uses some of the clock's helpers")]
mod clock;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use clock::Counted;
use ironflowx_cell::{FaultPoint, ManualClock, set_fault_hook};
use ironflowx_core::Timestamp;
use ironflowx_operations::{Engine, Fault};
use ironflowx_proto::{
    Call, EmitBatchRequest, EmitRequest, GetRunRequest, Operations, PutFunctionRequest, Run,
    RunStatus, StartRunRequest,
};
use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;

/// Whether the next commit kills the writer once it has answered.
static ARMED: AtomicBool = AtomicBool::new(false);
/// Whether the next append kills the writer before it begins, so its outcome is lost.
static LOSE_APPEND: AtomicBool = AtomicBool::new(false);
/// Once set, the next commit holds the writer once it has answered, before its fold, until the
/// sender is dropped.
static HOLD_FOLD: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);
/// Once set, the next commit sends the instant its append is synced, before it answers.
static SYNCED: Mutex<Option<oneshot::Sender<Instant>>> = Mutex::new(None);
/// Whether a read waiting for a fold tells `READ_WAITING`.
static TELL_READ: AtomicBool = AtomicBool::new(false);
static READ_WAITING: Notify = Notify::const_new();
/// Once set, the next read that waits for a fold sends the instant it begins to wait.
static READ_WAITS: Mutex<Option<oneshot::Sender<Instant>>> = Mutex::new(None);
/// One test at a time arms the hook.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn lose_the_writer(point: FaultPoint) {
    if point == FaultPoint::AfterFsync
        && let Some(synced) = SYNCED.lock().unwrap().take()
    {
        let _ = synced.send(Instant::now());
    }
    if point == FaultPoint::AfterAck {
        let held = HOLD_FOLD.lock().unwrap().take();
        if let Some(go) = held {
            let _ = go.recv();
        }
    }
    if point == FaultPoint::ReadWaitingForFold {
        if let Some(waits) = READ_WAITS.lock().unwrap().take() {
            let _ = waits.send(Instant::now());
        }
        if TELL_READ.swap(false, Ordering::SeqCst) {
            READ_WAITING.notify_one();
        }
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

const T: i64 = 1_800_000_000_000;
const WATCHDOG: Duration = Duration::from_secs(10);
/// The bound on a wait of `after_a_full_batch_the_driver_fires_again_at_once` that holds work no
/// contract bounds: a fire's decision, append, sync or fold, and the test's reads after it. With
/// 10 s, its wait for the last run's fire failed at run 5 of 1000 at P=20 on Linux under load.
const LOADED_WATCHDOG: Duration = Duration::from_secs(60);

/// 500 runs due at `T + 1 s` and one at `T + 7 s`; the event clock stands at `T + 8 s` and the
/// engine's clock at `T + 2 s`. The first fire takes the 500, a full batch, and leaves the run at
/// `T + 7 s`, 5 s ahead of the engine's clock but passed at the event time the next read judges
/// at: the driver reads again at once, and fires it, and the last run fails. The writer is held
/// once it has answered the first fire, before its fold, so the driver's next read waits for that
/// fold: it begins to wait less than 4 s after the fire's append is synced. The window holds the
/// writer's answer, the driver's wake on it and the start of its read, not the decision and append
/// of 500 runs nor their fold, which take seconds on a loaded machine. A driver that slept after
/// the fire, to its next wake-up or to that deadline by the engine's clock, would begin that read
/// 5 s after the answer at the least, as a sleep never ends early, and the answer comes after the
/// sync. One that judged that deadline by the engine's clock would never fire it.
#[tokio::test]
async fn after_a_full_batch_the_driver_fires_again_at_once() {
    let _alone = ALONE.lock().await;
    set_fault_hook(lose_the_writer);
    let dir = tempfile::tempdir().unwrap();
    let manual = ManualClock::new(Timestamp::from_millis(T));
    let clock = Counted::new(manual.clone());
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let engine = Arc::new(opened.engine);
    let admin = Call::with_key(opened.minted.unwrap());
    let put = |name: String, seconds, triggers| PutFunctionRequest {
        name,
        code: "v1".into(),
        run_timeout_seconds: Some(seconds),
        triggers,
        ..PutFunctionRequest::default()
    };
    // Five functions on `emit()`'s name, and 100 of it: 500 runs.
    for i in 0..5 {
        let triggered = put(format!("f{i}"), 1, vec![emit().name]);
        engine.put_function(&admin, triggered).await.unwrap();
    }
    let batch = EmitBatchRequest {
        items: vec![emit(); 100],
    };
    engine.emit_batch(&admin, batch).await.unwrap();
    let late = put("late".into(), 7, Vec::new());
    engine.put_function(&admin, late).await.unwrap();
    let start = StartRunRequest {
        function: "late".into(),
        ..StartRunRequest::default()
    };
    let late = engine.start_run(&admin, start).await.unwrap().run_id;
    let late = late.to_string();
    manual.set(Timestamp::from_millis(T + 8_000));
    let noted = EmitRequest {
        name: "order.noted".into(),
        ..emit()
    };
    engine.emit(&admin, noted).await.unwrap();
    manual.set(Timestamp::from_millis(T + 2_000));
    // Read back, so every commit is folded: the driver's first read waits for no fold.
    run(&engine, &admin, &late).await;
    let submitted = clock.on_writer();
    let (let_go, go) = mpsc::channel();
    *HOLD_FOLD.lock().unwrap() = Some(go);
    let (synced, fire_synced) = oneshot::channel();
    *SYNCED.lock().unwrap() = Some(synced);
    let (waits, read_waits) = oneshot::channel();
    *READ_WAITS.lock().unwrap() = Some(waits);
    let driver = tokio::spawn({
        let engine = engine.clone();
        async move { engine.drive_timers().await }
    });
    let synced = timeout(LOADED_WATCHDOG, fire_synced).await;
    let synced = synced.expect("the fire's append was synced").unwrap();
    let read = timeout(WATCHDOG, read_waits).await;
    let read = read.expect("the driver's read waits for the fold").unwrap();
    let took = read.saturating_duration_since(synced);
    assert!(
        took < Duration::from_secs(4),
        "the driver read again {took:?} after the full batch's append was synced"
    );
    drop(let_go);
    let fired = timeout(LOADED_WATCHDOG, async {
        while !timed_out(&run(&engine, &admin, &late).await) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    fired
        .await
        .expect("the driver fired the run after the full batch");
    // Three readings on, the driver has read after the last fire and decided, once its 5 s wait
    // with nothing pending, or two, has passed: a fire it decided then is counted. The bound
    // holds those two waits and the reads.
    let after = clock.off_writer() + 3;
    clock
        .read_off_writer_within(after, Duration::from_secs(10) + LOADED_WATCHDOG)
        .await;
    assert_eq!(clock.on_writer(), submitted + 2, "two fires");
    engine.begin_drain();
    let ended = timeout(WATCHDOG, driver).await;
    assert_eq!(ended.expect("the driver ended").unwrap(), Ok(()));
    let engine = Arc::into_inner(engine).expect("only the test holds the engine");
    engine.close().await;
}

async fn run(engine: &Engine, admin: &Call, run_id: &str) -> Run {
    let get = GetRunRequest {
        run_id: run_id.to_owned(),
        ..GetRunRequest::default()
    };
    engine.get_run(admin, get).await.unwrap()
}

fn timed_out(run: &Run) -> bool {
    let code = run.error.as_ref().and_then(|e| e.code.as_deref());
    (run.status, code) == (RunStatus::Failed, Some("ironflowx.run_timed_out"))
}
