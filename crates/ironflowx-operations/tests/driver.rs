//! The timer driver at the engine (T12): a commit that sets a deadline earlier than the one it
//! read, after that read, is fired on time; with nothing due it submits nothing, so appends
//! nothing, across its wake-ups; a far deadline's wait is cut to 5 s, so a clock moved past it
//! fires; a deadline passed by the event clock fires with the engine's clock behind it, and so
//! does the next batch after a full one; and a drain between its read and its fire ends it with
//! no fault. Its host's spawn and drain are
//! `ironflowx-host`'s tests, and a ledger fault is `tests/driver_fault.rs`.

#[path = "support/clock.rs"]
mod clock;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clock::Counted;
use ironflowx_cell::ManualClock;
use ironflowx_core::{Clock, Timestamp};
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{
    BeginStepRequest, Call, ClaimRunRequest, EmitBatchRequest, EmitRequest, GetRunRequest,
    ListEventsRequest, Operations, PutFunctionRequest, Run, RunStatus, StartRunRequest,
};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const T: i64 = 1_800_000_000_000;
const WATCHDOG: Duration = Duration::from_secs(10);

struct Opened<C> {
    dir: tempfile::TempDir,
    clock: Counted<C>,
    engine: Arc<Engine>,
    admin: Call,
}

async fn open<C: Clock + Clone + Send + Sync + 'static>(clock: C) -> Opened<C> {
    let dir = tempfile::tempdir().unwrap();
    let clock = Counted::new(clock);
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    Opened {
        dir,
        clock,
        engine: Arc::new(opened.engine),
        admin,
    }
}

impl<C> Opened<C> {
    /// Puts `name` with a run timeout of `seconds`.
    async fn put(&self, name: &str, seconds: u32) {
        self.put_triggered(name, seconds, Vec::new()).await;
    }

    async fn put_triggered(&self, name: &str, seconds: u32, triggers: Vec<String>) {
        let put = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            run_timeout_seconds: Some(seconds),
            triggers,
            ..PutFunctionRequest::default()
        };
        self.engine.put_function(&self.admin, put).await.unwrap();
    }

    /// Emits `count` events named `name`, in one batch.
    async fn emit(&self, name: &str, count: usize) {
        let item = EmitRequest {
            name: name.into(),
            data: None,
            content_type: None,
            metadata: None,
            version: None,
            idempotency_key: None,
        };
        let batch = EmitBatchRequest {
            items: vec![item; count],
        };
        self.engine.emit_batch(&self.admin, batch).await.unwrap();
    }

    async fn start(&self, name: &str) -> String {
        let start = StartRunRequest {
            function: name.into(),
            ..StartRunRequest::default()
        };
        let run_id = self
            .engine
            .start_run(&self.admin, start)
            .await
            .unwrap()
            .run_id
            .to_string();
        // Read back, so its commit is folded: a fold after the driver's read would wake it again.
        self.run(&run_id).await;
        run_id
    }

    async fn run(&self, run_id: &str) -> Run {
        let get = GetRunRequest {
            run_id: run_id.to_owned(),
            ..GetRunRequest::default()
        };
        self.engine.get_run(&self.admin, get).await.unwrap()
    }

    fn drive(&self) -> JoinHandle<Result<(), ironflowx_operations::Fault>> {
        let engine = self.engine.clone();
        tokio::spawn(async move { engine.drive_timers().await })
    }

    /// Drains: the driver ends with no fault, and the engine closes.
    async fn close(self, driver: JoinHandle<Result<(), ironflowx_operations::Fault>>) {
        self.engine.begin_drain();
        let ended = timeout(WATCHDOG, driver).await.expect("the driver ended");
        assert_eq!(ended.unwrap(), Ok(()));
        let engine = Arc::into_inner(self.engine).expect("only the test holds the engine");
        engine.close().await;
    }
}

fn timed_out(run: &Run) -> bool {
    let code = run.error.as_ref().and_then(|e| e.code.as_deref());
    (run.status, code) == (RunStatus::Failed, Some("ironflowx.run_timed_out"))
}

/// The driver reads "slow"'s 4 s deadline and is held at its comparison; a run of "quick" commits
/// a 1 s deadline and is folded; let go, the driver would sleep on "slow"'s. Read 2.5 s later,
/// "quick" has failed within a second of its deadline, and "slow" has not. A driver that missed
/// the commit after its read would sleep to "slow"'s deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_that_sets_an_earlier_deadline_is_fired_on_time() {
    let o = open(HostClock).await;
    o.put("slow", 4).await;
    o.put("quick", 1).await;
    let slow = o.start("slow").await;
    // Nothing else reads the clock now: the driver reads it for the next deadline, then to
    // compare: the second is held.
    let (held, release) = o.clock.hold(o.clock.off_writer() + 2);
    let driver = o.drive();
    timeout(WATCHDOG, held).await.expect("held").unwrap();
    let quick = o.start("quick").await;
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let run = o.run(&quick).await;
    assert!(timed_out(&run), "{run:?}");
    let deadline = run.deadline.expect("a deadline").as_millis();
    let late = run.ended_at.expect("ended").as_millis() - deadline;
    assert!(
        (0..1_000).contains(&late),
        "fired {late} ms after its deadline"
    );
    let run = o.run(&slow).await;
    assert_eq!(run.status, RunStatus::Queued, "{run:?}");
    o.close(driver).await;
}

/// With the engine's clock still, a run's deadline a second ahead wakes the driver each second.
/// Across four wake-ups nothing is due: the writer decides no submission and the log's bytes do
/// not change. Then the deadline passes, and the next wake-up fires it: one submission, counted
/// once the wake-up after it, a second on for a run due a second later, has begun.
#[tokio::test]
async fn with_nothing_due_the_driver_submits_nothing_across_its_wake_ups() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    o.put("charge", 1).await;
    o.put("idle", 2).await;
    let run_id = o.start("charge").await;
    o.start("idle").await;
    let (bytes, submitted) = (log(o.dir.path()), o.clock.on_writer());
    // Each wake-up reads it twice, for the next deadline and to compare it.
    let read = o.clock.off_writer() + 2 * 4;
    let driver = o.drive();
    o.clock.read_off_writer(read).await;
    assert!(log(o.dir.path()) == bytes, "the driver appended");
    assert_eq!(o.clock.on_writer(), submitted, "the driver submitted");
    clock.set(Timestamp::from_millis(T + 1_000));
    let fired = timeout(WATCHDOG, async {
        loop {
            let run = o.run(&run_id).await;
            if timed_out(&run) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    fired.await.expect("the driver fired it");
    // Three readings on, the driver has read after the fire and decided: a fire it decided then
    // is counted.
    o.clock.read_off_writer(o.clock.off_writer() + 3).await;
    assert_eq!(o.clock.on_writer(), submitted + 1, "one fire");
    o.close(driver).await;
}

/// 500 runs due at `T + 1 s` and one at `T + 3 s`; the event clock stands at `T + 5 s` and the
/// engine's clock at `T + 2 s`. The first fire takes the 500, a full batch, and leaves the run at
/// `T + 3 s`, ahead of the engine's clock but passed at the event time the next read judges at:
/// the driver fires again at once, within 4 s of its start, and the last run fails. Waiting for
/// its next wake-up, it would take 5 s; sleeping to that deadline by the clock, for good.
#[tokio::test]
async fn after_a_full_batch_the_driver_fires_again_at_once() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    for i in 0..5 {
        o.put_triggered(&format!("f{i}"), 1, vec!["order.placed".into()])
            .await;
    }
    o.emit("order.placed", 100).await;
    o.put("late", 3).await;
    let late = o.start("late").await;
    clock.set(Timestamp::from_millis(T + 5_000));
    o.emit("order.noted", 1).await;
    clock.set(Timestamp::from_millis(T + 2_000));
    let submitted = o.clock.on_writer();
    let started = Instant::now();
    let driver = o.drive();
    let fired = timeout(WATCHDOG, async {
        while !timed_out(&o.run(&late).await) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    fired
        .await
        .expect("the driver fired the run after the full batch");
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(4),
        "fired again {took:?} after it started"
    );
    // Three readings on, the driver has read after the last fire and decided, once its 5 s wait
    // with nothing pending, or two, has passed: a fire it decided then is counted.
    let after = o.clock.off_writer() + 3;
    o.clock
        .read_off_writer_within(after, Duration::from_secs(20))
        .await;
    assert_eq!(o.clock.on_writer(), submitted + 2, "two fires");
    o.close(driver).await;
}

/// With no deadline pending, the driver wakes 5 s after its read, reads again, and has submitted
/// nothing. One that fired with nothing pending would submit, and read
/// again at once; one that slept longer would miss the bound.
#[tokio::test]
async fn with_no_deadline_the_driver_wakes_every_five_seconds_and_submits_nothing() {
    let o = open(ManualClock::new(Timestamp::from_millis(T))).await;
    // Read once, so the bootstrap's commits are folded: a later fold would wake the driver.
    let list = ListEventsRequest::default();
    o.engine.list_events(&o.admin, list).await.unwrap();
    let submitted = o.clock.on_writer();
    let read = o.clock.off_writer();
    let driver = o.drive();
    // Each wake-up reads it twice, for the next deadline and to compare it.
    o.clock.read_off_writer(read + 2).await;
    let waiting = Instant::now();
    o.clock.read_off_writer(read + 4).await;
    let took = waiting.elapsed();
    // One reading more, the driver has decided after that wake: a fire it decided then is counted.
    o.clock.read_off_writer(read + 5).await;
    assert_eq!(
        o.clock.on_writer(),
        submitted,
        "submitted with nothing pending"
    );
    assert!(
        (2_500..7_000).contains(&took.as_millis()),
        "woke {took:?} after its read"
    );
    o.close(driver).await;
}

/// Exactly 500 runs due, and one a minute ahead: the fire takes the 500, a full batch, and leaves
/// nothing due, so the driver reads again and waits: one submission. A driver that fired again
/// after any full batch would submit twice.
#[tokio::test]
async fn a_full_batch_that_leaves_nothing_due_is_not_followed_by_a_fire() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    for i in 0..5 {
        o.put_triggered(&format!("f{i}"), 1, vec!["order.placed".into()])
            .await;
    }
    o.emit("order.placed", 100).await;
    o.put("later", 60).await;
    let later = o.start("later").await;
    clock.set(Timestamp::from_millis(T + 2_000));
    let submitted = o.clock.on_writer();
    // Its first wake-up reads it twice and fires; its second reads it twice and waits.
    let read = o.clock.off_writer() + 2 * 2;
    let driver = o.drive();
    o.clock.read_off_writer(read).await;
    assert_eq!(
        o.clock.on_writer(),
        submitted + 1,
        "one fire for the batch of 500"
    );
    assert_eq!(
        o.run(&later).await.status,
        RunStatus::Queued,
        "nothing else fired"
    );
    o.close(driver).await;
}

/// A run's deadline passed by the event clock, `T + 5 s` after an unrelated emit, while the
/// engine's clock is set back to `T`: the driver fires it at once, as the writer would find it
/// due, instead of waiting for the clock to pass it again.
#[tokio::test]
async fn a_deadline_passed_by_the_event_clock_fires_with_the_clock_set_back() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    o.put("charge", 1).await;
    let run_id = o.start("charge").await;
    clock.set(Timestamp::from_millis(T + 5_000));
    o.emit("order.noted", 1).await;
    clock.set(Timestamp::from_millis(T));
    let driver = o.drive();
    let fired = timeout(WATCHDOG, async {
        while !timed_out(&o.run(&run_id).await) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    fired
        .await
        .expect("the driver fired the run due by the event clock");
    o.close(driver).await;
}

/// A run due at `T + 120 s` holds a step due at `T + 30 s`; the last record is at `T + 40 s`. The
/// driver's read samples the clock at `T + 130 s`, past the run's deadline, so it names the run's;
/// held before it decides, the clock steps back to `T + 40 s`. Judged at the read's own event
/// time, the run's deadline has passed: it fires, and the writer, at `T + 40 s`, times the step
/// out, within 2.5 s. Judged by the clock read after, it would wait 5 s for its next wake-up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_set_back_between_the_read_and_the_decision_delays_nothing_due() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    o.put("charge", 120).await;
    let run_id = o.start("charge").await;
    let claim = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(30),
        wait_seconds: Some(0),
    };
    let claimed = o.engine.claim_run(&o.admin, claim).await.unwrap().unwrap();
    let begin = BeginStepRequest {
        lease: claimed.lease.to_string(),
        position: 1,
        name: "pay".into(),
        timeout_seconds: Some(30),
        ..BeginStepRequest::default()
    };
    o.engine.begin_step(&o.admin, begin).await.unwrap();
    clock.set(Timestamp::from_millis(T + 40_000));
    o.emit("order.noted", 1).await;
    // Read back, so the emit is folded before the driver's readings are counted.
    o.run(&run_id).await;
    clock.set(Timestamp::from_millis(T + 130_000));
    let (held, release) = o.clock.hold(o.clock.off_writer() + 2);
    let driver = o.drive();
    timeout(WATCHDOG, held).await.expect("held").unwrap();
    clock.set(Timestamp::from_millis(T + 40_000));
    let released = Instant::now();
    release.send(()).unwrap();
    let fired = timeout(WATCHDOG, async {
        loop {
            let run = o.run(&run_id).await;
            if run.error.as_ref().and_then(|e| e.code.as_deref())
                == Some("ironflowx.step_timed_out")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    fired.await.expect("the driver fired the step");
    let took = released.elapsed();
    assert!(
        took < Duration::from_millis(2_500),
        "the step due waited {took:?}"
    );
    o.close(driver).await;
}

/// A deadline a minute ahead: the driver sleeps on it for at most 5 s. The clock is moved past
/// it with no commit, and the driver's next wake-up fires it, within 7 s of the move: a wait cut
/// to 8 s would miss that.
#[tokio::test]
async fn a_far_deadlines_wait_is_cut_to_five_seconds() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    o.put("charge", 60).await;
    let run_id = o.start("charge").await;
    let read = o.clock.off_writer() + 2;
    let driver = o.drive();
    // It has read the deadline and compared it: it waits now.
    o.clock.read_off_writer(read).await;
    let moved = Instant::now();
    clock.set(Timestamp::from_millis(T + 60_000));
    let fired = timeout(WATCHDOG, async {
        while !timed_out(&o.run(&run_id).await) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    fired.await.expect("the driver woke and fired");
    let took = moved.elapsed();
    assert!(
        took < Duration::from_secs(7),
        "fired {took:?} after the clock passed it"
    );
    o.close(driver).await;
}

/// The driver reads a passed deadline and is held at its reading of the clock, before it decides;
/// a drain begins; let go, it decides to fire, the fire is refused, and the driver ends with no
/// fault, the run not failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drain_between_the_drivers_read_and_its_fire_ends_it_with_no_fault() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    o.put("charge", 1).await;
    let run_id = o.start("charge").await;
    clock.set(Timestamp::from_millis(T + 1_000));
    // Its first wake-up reads it for the next deadline, then to compare it: the second is held.
    let (held, release) = o.clock.hold(o.clock.off_writer() + 2);
    let driver = o.drive();
    timeout(WATCHDOG, held).await.expect("held").unwrap();
    o.engine.begin_drain();
    release.send(()).unwrap();
    let ended = timeout(WATCHDOG, driver).await.expect("the driver ended");
    assert_eq!(ended.unwrap(), Ok(()));
    assert_eq!(
        o.run(&run_id).await.status,
        RunStatus::Queued,
        "nothing fired"
    );
    let engine = Arc::into_inner(o.engine).expect("only the test holds the engine");
    engine.close().await;
}

/// The ledger segment names and their durable bytes in name order.
fn log(root: &Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let ledger = std::fs::read_dir(root.join("ledgers"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("log").is_dir())
        .expect("the ledger");
    let mut files: Vec<_> = std::fs::read_dir(ledger.join("log"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
        .collect();
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    assert!(!files.is_empty());
    files
}
