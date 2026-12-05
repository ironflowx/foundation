//! The timer driver at the engine (T12): a commit that sets a deadline earlier than the one it
//! sleeps on is fired on time, and with nothing due it submits nothing, so appends nothing, across
//! its wake-ups. Its host's spawn and drain are `ironflowx-host`'s tests, and a ledger fault is
//! `tests/driver_fault.rs`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ironflowx_cell::ManualClock;
use ironflowx_core::{Clock, Timestamp};
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{
    Call, GetRunRequest, Operations, PutFunctionRequest, Run, RunStatus, StartRunRequest,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const T: i64 = 1_800_000_000_000;
const WATCHDOG: Duration = Duration::from_secs(10);

/// A clock that counts its readings: off the ledger writer's thread, the driver's among them, and
/// on it, one for each submission the writer decides.
#[derive(Clone)]
struct Counted<C> {
    clock: C,
    off_writer: Arc<watch::Sender<usize>>,
    on_writer: Arc<AtomicUsize>,
}

impl<C> Counted<C> {
    fn new(clock: C) -> Self {
        Self {
            clock,
            off_writer: Arc::new(watch::channel(0).0),
            on_writer: Arc::default(),
        }
    }

    fn off_writer(&self) -> usize {
        *self.off_writer.borrow()
    }

    fn on_writer(&self) -> usize {
        self.on_writer.load(Ordering::SeqCst)
    }

    /// Waits until the readings off the writer's thread reach `count`.
    async fn read_off_writer(&self, count: usize) {
        let mut rx = self.off_writer.subscribe();
        timeout(WATCHDOG, rx.wait_for(|n| *n >= count))
            .await
            .expect("the readings came")
            .unwrap();
    }
}

impl<C: Clock> Clock for Counted<C> {
    fn now(&self) -> Timestamp {
        if std::thread::current().name() == Some("ironflowx-ledger-writer") {
            self.on_writer.fetch_add(1, Ordering::SeqCst);
        } else {
            self.off_writer.send_modify(|n| *n += 1);
        }
        self.clock.now()
    }
}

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
        let put = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            run_timeout_seconds: Some(seconds),
            ..PutFunctionRequest::default()
        };
        self.engine.put_function(&self.admin, put).await.unwrap();
    }

    async fn start(&self, name: &str) -> String {
        let start = StartRunRequest {
            function: name.into(),
            ..StartRunRequest::default()
        };
        let started = self.engine.start_run(&self.admin, start).await.unwrap();
        started.run_id.to_string()
    }

    async fn run(&self, run_id: &str) -> Run {
        let get = GetRunRequest {
            run_id: run_id.to_owned(),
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

/// The driver reads "slow"'s 4 s deadline and sleeps on it; then a run of "quick" commits a 1 s
/// deadline. Read 2.5 s later, "quick" has failed within a second of its deadline, and "slow" has
/// not. A driver deaf to commits would sleep to "slow"'s deadline.
#[tokio::test]
async fn a_commit_that_sets_an_earlier_deadline_is_fired_on_time() {
    let o = open(HostClock).await;
    o.put("slow", 4).await;
    o.put("quick", 1).await;
    let slow = o.start("slow").await;
    // Nothing else reads the clock now: the driver reads it for the next deadline, and once to
    // compare, then waits.
    let read = o.clock.off_writer() + 2;
    let driver = o.drive();
    o.clock.read_off_writer(read).await;
    let quick = o.start("quick").await;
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
/// not change. Then the deadline passes, and the next wake-up fires it: one submission.
#[tokio::test]
async fn with_nothing_due_the_driver_submits_nothing_across_its_wake_ups() {
    let clock = ManualClock::new(Timestamp::from_millis(T));
    let o = open(clock.clone()).await;
    o.put("charge", 1).await;
    let run_id = o.start("charge").await;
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
    assert_eq!(o.clock.on_writer(), submitted + 1, "one fire");
    o.close(driver).await;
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
