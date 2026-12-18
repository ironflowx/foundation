//! `functions.feature`, `execution.feature`, `journal.feature`, `relabel.feature` and
//! `explain.feature` and `sleep.feature`, on the engine
//! and, but for what is `@local`, through the door. A scenario tagged `@pending` is not built yet:
//! it runs apart, is reported, and fails the run if it passes, so its tag is dropped when it can
//! be.

#[path = "../support/log.rs"]
mod ledger_log;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cucumber::writer::Stats as _;
use cucumber::{World, given, then, when};
use ironflowx_cell::ManualClock;
use ironflowx_core::{Clock, ErrorKind, Lease, Scope, Secret, Timestamp};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, EmitBatchRequest, EmitRequest,
    EmitResponse, Event, EventPage, FailRunRequest, FailRunResponse, FailStepRequest,
    FailStepResponse, GetFunctionRequest, GetRunRequest, HeartbeatRequest, HeartbeatResponse,
    JournalEntry, ListEventsRequest, ListFunctionsRequest, ListRunsRequest, OpError, Operations,
    PutFunctionRequest, PutFunctionResponse, ReleaseRunRequest, Run, RunEnd, RunError, RunJournal,
    RunStatus, RunSummary, StartRunRequest, StartRunResponse, StepRef, WhoamiRequest,
};
use tempfile::TempDir;

use super::adapter::{Adapter, SERVED, selected};

#[path = "explain.rs"]
mod explain;
#[path = "journal.rs"]
pub(super) mod journal;
use super::adapter::Served;
#[path = "relabel.rs"]
mod relabel;
#[path = "sleep.rs"]
mod sleep;
#[path = "timeouts.rs"]
mod timeouts;

/// How many cases of each file pass on the engine, and through the door, an outline once per
/// example; and how many are pending, on the engine and through the door.
pub const FUNCTION_RUNS: (usize, usize) = (46, 46);
pub const FUNCTION_PENDING: (usize, usize) = (0, 0);
pub const EXECUTION_RUNS: (usize, usize) = (83, 69);
pub const EXECUTION_PENDING: (usize, usize) = (0, 0);
pub const JOURNAL_RUNS: (usize, usize) = (28, 26);
pub const JOURNAL_PENDING: (usize, usize) = (0, 0);
/// `relabel.feature`.
pub const RELABEL_RUNS: (usize, usize) = (15, 14);
pub const RELABEL_PENDING: (usize, usize) = (0, 0);
/// `explain.feature`.
pub const EXPLAIN_RUNS: (usize, usize) = (34, 27);
pub const EXPLAIN_PENDING: (usize, usize) = (0, 0);
/// `sleep.feature`.
pub const SLEEP_RUNS: (usize, usize) = (17, 16);
pub const SLEEP_PENDING: (usize, usize) = (0, 0);
/// `timeouts.feature`: the step timeouts, retried and final (TMR-020 to 029, 034 and XPL-023),
/// TMR-030 to TMR-033, TMR-035 to TMR-038, both rows of TMR-039, XPL-024 and XPL-025 are built;
/// TMR-028, TMR-033 and TMR-037 are `@local`, and TMR-038 (`@door:http`) runs only through the
/// door.
pub const TIMEOUT_RUNS: (usize, usize) = (26, 24);
pub const TIMEOUT_PENDING: (usize, usize) = (0, 0);

const T: i64 = 1_800_000_000_000;

#[derive(World)]
#[world(init = Self::new)]
pub struct Runs {
    /// Whether the engine is served through the door.
    remote: bool,
    /// The engine's clock, under either adapter, so a step can move it.
    clock: ManualClock,
    // Before `dir`: the engine must close before its directory goes.
    ops: Option<Adapter>,
    dir: TempDir,
    /// Key texts: the bootstrap key's, the builder's, the executor's, another executor's, and the
    /// key a FUN-008 row names.
    bootstrap: Option<String>,
    builder: Option<String>,
    executor: Option<String>,
    another: Option<String>,
    key: Option<String>,
    put: Option<Result<PutFunctionResponse, OpError>>,
    /// The first put of a scenario that puts twice.
    first_put: Option<PutFunctionResponse>,
    /// The names on each page of a listing, in order.
    pages: Vec<Vec<String>>,
    /// The scenario's other run, and the claims of a step that claims more than once.
    other_run: Option<String>,
    claims: Vec<Option<Claim>>,
    /// The run a scenario is about, and the lease of its claim.
    run_id: Option<String>,
    /// The runs a scenario started, in order.
    started: Vec<String>,
    /// How long the last claim took.
    took: Option<Duration>,
    lease: Option<String>,
    claim: Option<Result<Option<Claim>, OpError>>,
    /// The leases of a step that claims more than one run, in order.
    leases: Vec<String>,
    /// The run as it read before the call a step compares it after.
    before: Option<Run>,
    /// What the last begin, step completion or heartbeat answered.
    begun: Option<BeginStepResponse>,
    /// What each begin of a replay answered, in order.
    replayed: Vec<BeginStepResponse>,
    completed: Option<CompleteStepResponse>,
    beat: Option<HeartbeatResponse>,
    step_failure: Option<FailStepResponse>,
    run_retry: Option<Timestamp>,
    ended: Option<RunEnd>,
    failed_at: Option<Timestamp>,
    delays: Vec<i64>,
    end_event: Option<Event>,
    expected_error: Option<RunError>,
    repeated_call: Option<RepeatedCall>,
    repeated_answer: Option<LeaseAnswer>,
    repeated_again: Option<LeaseAnswer>,
    /// The runs of the last claims, in order.
    claimed: Vec<String>,
    /// A claim is to wait while the next step starts a run.
    waiting: bool,
    /// Where the engine's clock tells of each reading off the writer's thread, once armed.
    told: Arc<Mutex<Option<Sender<()>>>>,
    /// How the last call ended.
    outcome: Option<Result<(), OpError>>,
    /// What the scenario's emits answered, an emit or each event a batch stored, in order; and the
    /// last emit sent.
    emitted: Vec<EmitResponse>,
    sent: Option<EmitRequest>,
    /// What the last call named: a "run" or a "function", which a refusal names.
    subject: &'static str,
    /// What the last start answered, when it was taken.
    start: Option<StartRunResponse>,
    /// The runs of each listing, in order, every page of it in turn.
    listed: Vec<Vec<RunSummary>>,
    /// What the last list of events answered.
    events: Option<EventPage>,
    /// What the last journal read answered, and each run's journal as a step read it.
    journal: Option<Result<RunJournal, OpError>>,
    journals: Vec<RunJournal>,
    /// The last journal page's next cursor, and the entries of the pages read since a first one.
    next: Option<String>,
    paged: Vec<JournalEntry>,
    /// The input and output a step sent, for its journal entries to match.
    journal_bytes: (Option<Vec<u8>>, Option<Vec<u8>>),
    relabel: relabel::State,
    explain: explain::State,
    sleep: sleep::State,
    timeouts: timeouts::State,
    /// The lease a claim asks for, unless its step names one: `timeouts.feature`'s 30 seconds
    /// once its function is put, else the engine's default.
    lease_seconds: Option<u32>,
    /// What the last read of a run that may wait answered, and the journal length a read is to
    /// wait from while the next step changes the run.
    read_run: Option<Result<Run, OpError>>,
    waiting_read: Option<u32>,
}

impl Served for Runs {
    fn set_remote(&mut self, remote: bool) {
        self.remote = remote;
    }

    fn take_ops(&mut self) -> Option<Adapter> {
        self.ops.take()
    }
}

/// A World of a run file, whose engine writes to a directory of the World's own, which
/// [`scratch_dir`] makes. [`run`]'s After hook removes it with [`remove_aside`] once the engine is
/// closed. If the hook does not start that removal, the World's drop removes it, on the thread that
/// polls the scenarios.
pub trait Scratch {
    fn dir(&mut self) -> &mut TempDir;
}

impl Scratch for Runs {
    fn dir(&mut self) -> &mut TempDir {
        &mut self.dir
    }
}

/// A new directory for a [`Scratch`] World, made [`aside`].
pub(super) async fn scratch_dir() -> TempDir {
    let what = "the creation of the scenario's directory";
    aside(what, || tempfile::tempdir().unwrap()).await
}

/// Removes each of `dirs` on a thread of its own ([`Aside`]), and waits for each removal as
/// [`aside`] does. Once its thread has started, a removal is that thread's: the directory's drop
/// does not do it again on the step's thread, whatever the wait finds. Every removal starts before
/// the first wait, so a wait that fails leaves no directory to a drop. If a thread cannot start,
/// the drop still removes that directory. An error is ignored, as the drop ignores it.
///
/// The first removal that does not end within [`ASIDE`] fails the step or hook that waits. Its
/// message names that directory. Then `remove_aside` does not wait for the other removals. Each
/// removal that has not ended goes on in its thread, until it ends or the process ends. What it has
/// not removed by then stays: the directory, in the system's temporary directory, and what is still
/// in it. No later run reads it, uses it or removes it. `tempfile` gives each directory a new
/// random name, and makes it only where no file has that name. The directory stays until a person,
/// or the system's cleaning of its temporary directory, removes it. Nothing here tries again. A
/// second removal would wait as the first one does, and on the step's thread it would hold every
/// scenario.
pub(super) async fn remove_aside<'a>(dirs: impl IntoIterator<Item = &'a mut TempDir>) {
    let removals: Vec<_> = dirs
        .into_iter()
        .map(|dir| {
            let path = dir.path().to_owned();
            let what = format!("the removal of the directory {}", path.display());
            let removal = Aside::start(move || std::fs::remove_dir_all(path));
            dir.disable_cleanup(true);
            (what, removal)
        })
        .collect();
    for (what, removal) in removals {
        let _ = removal.wait(&what).await;
    }
}

impl fmt::Debug for Runs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runs")
            .field("put", &self.put)
            .field("claim", &self.claim)
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

/// The scenario's clock, which tells `told` of each reading off the ledger writer's thread: an
/// admission's, or a claim's read's.
#[derive(Clone)]
struct Told<C> {
    clock: C,
    told: Arc<Mutex<Option<Sender<()>>>>,
}

impl<C> Told<C> {
    fn new(clock: C, told: &Arc<Mutex<Option<Sender<()>>>>) -> Self {
        Self {
            clock,
            told: told.clone(),
        }
    }
}

impl<C: Clock> Clock for Told<C> {
    fn now(&self) -> Timestamp {
        if std::thread::current().name() != Some("ironflowx-ledger-writer")
            && let Some(tx) = &*self.told.lock().unwrap()
        {
            let _ = tx.send(());
        }
        self.clock.now()
    }
}

fn call(key: &str) -> Call {
    Call::with_key(Secret::new(key.to_owned()))
}

fn scopes(text: &str) -> BTreeSet<Scope> {
    text.split(['"', ',', ' '])
        .filter(|s| !s.is_empty() && *s != "and")
        .map(|s| s.parse().expect("a scope"))
        .collect()
}

/// How long [`Aside`] gives its work: far more than a loaded machine takes to read or remove a
/// scenario's files.
const ASIDE: Duration = Duration::from_secs(60);

/// What `f` returns, run on a thread of its own: [`Aside::start`], then [`Aside::wait`].
pub(super) async fn aside<T: Send + 'static>(
    what: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    Aside::start(f).wait(what).await
}

/// Work on a thread of its own. One thread polls all of a feature's scenarios, so a step that
/// waits on it holds the calls of the others: a host closes a connection that sends nothing for
/// 10 seconds (the app's issue #11). The thread is not one of the runtime's blocking pool,
/// because the runtime waits for those when it shuts down: a thread left behind here ends with
/// the process. [`aside_yields`] checks that a step lets its thread run while the work waits.
///
/// An `Aside` that is dropped before its work is joined (its wait failed, or was dropped) gives
/// the thread's handle to a new thread ([`aside_drop`]). Work that is done holds its value in
/// that handle, and the handle's drop drops the value: on the step's thread, its drop could wait
/// too. [`aside_hands_over`] checks this.
struct Aside<T: Send + 'static> {
    thread: Option<std::thread::JoinHandle<(T, Duration)>>,
    started: Instant,
}

impl<T: Send + 'static> Aside<T> {
    /// Starts `f` on its thread, which times `f`.
    fn start(f: impl FnOnce() -> T + Send + 'static) -> Self {
        let started = Instant::now();
        let thread = std::thread::spawn(move || (f(), started.elapsed()));
        Self {
            thread: Some(thread),
            started,
        }
    }

    /// What the work returns. The step fails, and names `what`, if the work takes longer than
    /// [`ASIDE`]. Each time, the clock is read before the thread is asked, so work that is not
    /// done when asked was not done in the time read. Work that ends past the bound, before the
    /// next ask, fails by its thread's own time. Its value is then dropped [`aside_drop`]. The
    /// bound is on the work: the join after it waits for the thread to end, which it does not
    /// bound.
    async fn wait(mut self, what: &str) -> T {
        let thread = loop {
            let waited = self.started.elapsed();
            if let Some(thread) = self.thread.take_if(|thread| thread.is_finished()) {
                break thread;
            }
            assert!(waited < ASIDE, "{what}: not done in {ASIDE:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let (value, took) = thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        if took >= ASIDE {
            aside_drop(value);
            panic!("{what}: not done in {ASIDE:?}: it took {took:?}");
        }
        value
    }
}

impl<T: Send + 'static> Drop for Aside<T> {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            aside_drop(thread);
        }
    }
}

/// Drops `value` on a thread of its own, because its drop can wait. If that thread cannot start,
/// `value` is dropped here.
fn aside_drop(value: impl Send + 'static) {
    let _ = std::thread::Builder::new().spawn(move || drop(value));
}

/// Whether [`run`] has checked [`aside`] in this process.
static ASIDE_CHECKED: AtomicBool = AtomicBool::new(false);

/// How long [`aside_yields`] lets the work's wait go on before it releases it.
const ASIDE_HELD: Duration = Duration::from_millis(500);

/// How long each wait of [`aside_yields`] and [`aside_hands_over`] for what it needs goes on:
/// past it, the check fails.
const BACKSTOP: Duration = Duration::from_secs(10);

/// A step that awaits [`aside`] lets its thread run while the work waits. The work tells, from
/// its own thread, that its wait began. A future joined with the step, on the step's thread, then
/// lets [`ASIDE_HELD`] pass, sees one more poll of `aside` that answers Pending, and only then
/// releases the work. Each of that future's two waits ends [`BACKSTOP`] after its own start; the
/// work waits twice as long for its release, so it outlasts both. An `aside` that runs its work
/// on the step's thread, that joins at once, or that yields for less than `ASIDE_HELD` and then
/// blocks, holds the step's thread until the work gives up, and then fails. This check does not
/// time a poll: it does not find an `aside` whose poll holds the step's thread for a time that
/// ends before the work gives up, such as one that yields for longer than `ASIDE_HELD` and only
/// then blocks.
async fn aside_yields() {
    let here = std::thread::current().id();
    let (began, wait_began) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let waits = aside("the wait of aside's check", move || {
        began.send(std::thread::current().id()).unwrap();
        released.recv_timeout(2 * BACKSTOP).is_ok()
    });
    let pending = &AtomicUsize::new(0);
    let mut waits = std::pin::pin!(waits);
    let counted = std::future::poll_fn(|cx| {
        let poll = waits.as_mut().poll(cx);
        if poll.is_pending() {
            pending.fetch_add(1, Ordering::Relaxed);
        }
        poll
    });
    // Each of its two waits ends `BACKSTOP` after its own start. If one ends, `release` is
    // dropped, which ends the work's wait, and the assert after the join names the fault.
    let releases = async move {
        let start = Instant::now();
        let thread = loop {
            if let Ok(thread) = wait_began.try_recv() {
                break thread;
            }
            if start.elapsed() >= BACKSTOP {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        assert_ne!(thread, here, "aside runs its work on a thread of its own");
        let began = Instant::now();
        tokio::time::sleep(ASIDE_HELD).await;
        let seen = pending.load(Ordering::Relaxed);
        while pending.load(Ordering::Relaxed) == seen {
            if began.elapsed() >= BACKSTOP {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let _ = release.send(());
    };
    let (was_released, ()) = tokio::join!(biased; counted, releases);
    assert!(
        was_released,
        "the step that awaits aside yields while its work waits"
    );
}

/// An [`Aside`] that is dropped before its work is joined does not drop the work's value on the
/// step's thread. The work is done before the drop, so its value is in the thread's handle; the
/// value tells the thread that drops it.
async fn aside_hands_over() {
    struct Tells(Sender<std::thread::ThreadId>);
    impl Drop for Tells {
        fn drop(&mut self) {
            let _ = self.0.send(std::thread::current().id());
        }
    }
    let here = std::thread::current().id();
    let (tell, dropped) = std::sync::mpsc::channel();
    let work = Aside::start(move || Tells(tell));
    // The clock is read before the thread is asked, as in `Aside::wait`.
    let start = Instant::now();
    loop {
        let waited = start.elapsed();
        if work
            .thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
        {
            break;
        }
        assert!(
            waited < BACKSTOP,
            "the work of aside's check of its drop: not done in {BACKSTOP:?}"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    drop(work);
    let on = dropped
        .recv_timeout(BACKSTOP)
        .expect("the value of a dropped aside is dropped");
    assert_ne!(
        on, here,
        "an aside dropped before its join drops its work's value on a thread of its own"
    );
}

impl Runs {
    async fn new() -> Self {
        Self {
            remote: false,
            clock: ManualClock::new(Timestamp::from_millis(T)),
            ops: None,
            dir: scratch_dir().await,
            bootstrap: None,
            builder: None,
            executor: None,
            another: None,
            key: None,
            put: None,
            first_put: None,
            pages: Vec::new(),
            other_run: None,
            claims: Vec::new(),
            run_id: None,
            started: Vec::new(),
            took: None,
            lease: None,
            claim: None,
            leases: Vec::new(),
            before: None,
            begun: None,
            replayed: Vec::new(),
            completed: None,
            beat: None,
            step_failure: None,
            run_retry: None,
            ended: None,
            failed_at: None,
            delays: Vec::new(),
            end_event: None,
            expected_error: None,
            repeated_call: None,
            repeated_answer: None,
            repeated_again: None,
            claimed: Vec::new(),
            waiting: false,
            told: Arc::default(),
            outcome: None,
            emitted: Vec::new(),
            sent: None,
            subject: "run",
            start: None,
            listed: Vec::new(),
            events: None,
            journal: None,
            journals: Vec::new(),
            next: None,
            paged: Vec::new(),
            journal_bytes: (None, None),
            relabel: relabel::State::default(),
            explain: explain::State::default(),
            sleep: sleep::State::default(),
            timeouts: timeouts::State::default(),
            lease_seconds: None,
            read_run: None,
            waiting_read: None,
        }
    }

    fn ops(&self) -> &Adapter {
        self.ops.as_ref().expect("a fresh engine")
    }

    async fn create(&self, scopes: BTreeSet<Scope>) -> String {
        let bootstrap = call(self.bootstrap.as_ref().expect("the bootstrap key"));
        let req = CreateKeyRequest {
            scopes,
            ..CreateKeyRequest::default()
        };
        let created = self.ops().create_key(&bootstrap, req).await.unwrap();
        created.key.expose().to_owned()
    }

    /// The builder's call, created with `read` and `write` if no step made one.
    async fn builder(&mut self) -> Call {
        if self.builder.is_none() {
            self.builder = Some(self.create(scopes("read write")).await);
        }
        call(self.builder.as_ref().unwrap())
    }

    fn executor(&self) -> Call {
        call(self.executor.as_ref().expect("an executor"))
    }

    async fn run(&self) -> Run {
        let bootstrap = call(self.bootstrap.as_ref().expect("the bootstrap key"));
        let run_id = self.run_id.clone().expect("a run");
        let req = GetRunRequest {
            run_id,
            ..GetRunRequest::default()
        };
        self.ops().get_run(&bootstrap, req).await.unwrap()
    }

    async fn start(&mut self) {
        let builder = self.builder().await;
        let req = StartRunRequest {
            function: "charge".into(),
            ..StartRunRequest::default()
        };
        let started = self.ops().start_run(&builder, req).await.unwrap();
        assert!(!started.duplicate);
        self.run_id = Some(started.run_id.to_string());
        self.started.push(started.run_id.to_string());
    }

    async fn claim(&self, cx: &Call, functions: &[&str]) -> Result<Option<Claim>, OpError> {
        self.claim_for(cx, functions, self.lease_seconds).await
    }

    /// A zero-wait claim that asks for a lease of `lease_seconds`.
    async fn claim_for(
        &self,
        cx: &Call,
        functions: &[&str],
        lease_seconds: Option<u32>,
    ) -> Result<Option<Claim>, OpError> {
        let req = ClaimRunRequest {
            functions: functions.iter().map(|f| (*f).to_owned()).collect(),
            lease_seconds,
            wait_seconds: Some(0),
        };
        let bootstrap = call(self.bootstrap.as_ref().expect("the bootstrap key"));
        super::claim::claim_after_fold(self.ops(), &bootstrap, self.run_id.as_deref(), cx, req)
            .await
    }

    /// The call of "another executor", made with a second `execute` key if the scenario has none.
    async fn another(&mut self) -> Call {
        if self.another.is_none() {
            self.another = Some(self.create(scopes("execute")).await);
        }
        call(self.another.as_ref().unwrap())
    }

    /// Another executor's claim of "charge", without waiting: the run as it read before, and the
    /// claim, for the steps that follow.
    async fn another_claims(&mut self) {
        let another = self.another().await;
        self.before = Some(self.run().await);
        self.claim = Some(self.claim(&another, &["charge@v1"]).await);
    }

    async fn begin(&self, cx: &Call, lease: &str, position: u32, name: &str) -> BeginStepResponse {
        let req = BeginStepRequest {
            lease: lease.to_owned(),
            position,
            name: name.to_owned(),
            ..BeginStepRequest::default()
        };
        self.ops().begin_step(cx, req).await.unwrap()
    }

    async fn release(&self, cx: &Call, lease: &str) -> Result<Timestamp, OpError> {
        let req = ReleaseRunRequest {
            lease: lease.to_owned(),
        };
        self.ops().release_run(cx, req).await
    }

    /// The executor claims the scenario's run: its lease.
    async fn claim_it(&mut self) {
        let claim = self.claim(&self.executor(), &["charge@v1"]).await.unwrap();
        let claim = claim.expect("a due run");
        assert_eq!(Some(claim.lease.run.to_string()), self.run_id);
        self.lease = Some(claim.lease.to_string());
    }

    async fn put_def(&mut self, req: PutFunctionRequest) -> Result<PutFunctionResponse, OpError> {
        let builder = self.builder().await;
        self.ops().put_function(&builder, req).await
    }

    async fn get(&mut self, name: &str) -> ironflowx_proto::Function {
        let builder = self.builder().await;
        let req = GetFunctionRequest { name: name.into() };
        self.ops().get_function(&builder, req).await.unwrap()
    }

    /// An executor's claim of `pairs`, made with a key of its own if the scenario has none.
    async fn executor_claims(&mut self, pairs: &[&str]) -> Option<Claim> {
        if self.executor.is_none() {
            self.executor = Some(self.create(scopes("execute")).await);
        }
        self.claim(&self.executor(), pairs).await.unwrap()
    }

    /// Another executor claims the scenario's run, as execution `execution`: its lease, which is
    /// the scenario's from then on.
    async fn another_execution(&mut self, execution: u32) -> String {
        let another = self.another().await;
        let claim = self.claim(&another, &["charge@v1"]).await.unwrap();
        let claim = claim.expect("the run is due");
        assert_eq!(claim.lease.execution, execution);
        let lease = claim.lease.to_string();
        self.lease = Some(lease.clone());
        lease
    }

    /// The executor begins step `position` and completes it with `output`.
    async fn completes(&self, position: u32, name: &str, output: &[u8]) {
        let (cx, lease) = (self.executor(), self.lease.clone().unwrap());
        let begun = self.begin(&cx, &lease, position, name).await;
        assert_eq!(
            begun,
            BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            },
            "{position}"
        );
        let req = CompleteStepRequest {
            lease,
            position,
            output: Some(output.to_vec()),
        };
        self.ops().complete_step(&cx, req).await.unwrap();
    }

    fn lease(&self) -> String {
        self.lease.clone().expect("a lease")
    }

    async fn report_step(&mut self, req: FailStepRequest) {
        self.failed_at = Some(self.clock.now());
        let answer = self.ops().fail_step(&self.executor(), req).await;
        self.step_failure = answer.as_ref().ok().cloned();
        self.outcome = Some(answer.map(drop));
    }

    async fn report_run(&mut self, req: FailRunRequest) {
        self.failed_at = Some(self.clock.now());
        let answer = self.ops().fail_run(&self.executor(), req).await;
        self.outcome = Some(answer.map(|answer| match answer {
            FailRunResponse::Retry { due_at } => self.run_retry = Some(due_at),
            FailRunResponse::Ended(end) => self.ended = Some(end),
        }));
    }

    async fn end(&self, steps: u32, output: Option<Vec<u8>>) -> RunEnd {
        let req = CompleteRunRequest {
            lease: self.lease(),
            steps,
            output,
        };
        self.ops()
            .complete_run(&self.executor(), req)
            .await
            .unwrap()
    }

    fn retry_due(&self) -> Timestamp {
        match self.step_failure {
            Some(FailStepResponse::Retry { due_at }) => due_at,
            _ => self.run_retry.expect("expected a retry"),
        }
    }

    async fn retry_claimed(&mut self) -> Claim {
        let due = self.retry_due();
        let run = self.run().await;
        assert_eq!((run.status, run.due_at), (RunStatus::Queued, Some(due)));
        self.clock
            .step(due.as_millis() - self.clock.now().as_millis());
        let other = self.another().await;
        let claim = self
            .claim(&other, &["charge@v1"])
            .await
            .unwrap()
            .expect("the retry is due");
        assert_eq!(
            (claim.lease.run, claim.lease.execution),
            (run.run_id, run.execution + 1)
        );
        self.lease = Some(claim.lease.to_string());
        self.executor = self.another.take();
        self.step_failure = None;
        self.run_retry = None;
        claim
    }

    async fn only_event(&self) -> Event {
        let cx = call(self.bootstrap.as_ref().unwrap());
        let page = self
            .ops()
            .list_events(
                &cx,
                ListEventsRequest {
                    limit: None,
                    cursor: None,
                    name: None,
                },
            )
            .await
            .unwrap();
        assert_eq!((page.events.len(), page.next), (1, None));
        page.events.into_iter().next().unwrap()
    }

    /// Both adapters own their engine's directory. After GetRun's fold barrier, a repeat cannot
    /// have changed its log, even if it would have written the same values to the read store.
    /// The files are read [`aside`].
    async fn log(&self) -> Vec<(std::ffi::OsString, Vec<u8>)> {
        let root = if self.remote {
            self.dir.path().join("data")
        } else {
            self.dir.path().to_path_buf()
        };
        aside("the read of the ledger's log", move || {
            ledger_log::log(&root)
        })
        .await
    }

    /// The builder emits `req`, which must be taken: its answer.
    async fn emit(&mut self, req: EmitRequest) -> EmitResponse {
        let builder = self.builder().await;
        self.sent = Some(req.clone());
        let emitted = self.ops().emit(&builder, req).await.unwrap();
        self.emitted.push(emitted.clone());
        emitted
    }

    /// The runs of "charge@v1", claimed without waiting until a claim is empty, in claim order.
    async fn claim_all(&mut self) -> Vec<Claim> {
        let mut claims = Vec::new();
        while let Some(claim) = self.executor_claims(&["charge@v1"]).await {
            claims.push(claim);
            assert!(claims.len() <= 10, "the claims end");
        }
        claims
    }

    fn refused(&self, kind: ErrorKind) -> &OpError {
        match self.outcome.as_ref().expect("a call") {
            Err(e) if e.kind == kind => e,
            other => panic!("expected {kind:?}, got {other:?}"),
        }
    }
}

// ---- Background ----

#[given("a fresh engine")]
async fn fresh(w: &mut Runs) {
    if w.remote {
        let data = w.dir.path().join("data");
        let clock = Told::new(w.clock.clone(), &w.told);
        let (served, key) = Adapter::served_on(&data, clock).await;
        w.bootstrap = Some(key);
        w.ops = Some(served);
        return;
    }
    let clock = Told::new(w.clock.clone(), &w.told);
    let opened = Engine::open(w.dir.path(), clock, None).await.unwrap();
    w.bootstrap = Some(
        opened
            .minted
            .expect("a fresh engine mints")
            .expose()
            .to_owned(),
    );
    w.ops = Some(Adapter::Engine(opened.engine));
}

#[given(regex = r"^a builder with scopes (.+)$")]
async fn builder(w: &mut Runs, held: String) {
    w.builder = Some(w.create(scopes(&held)).await);
}

#[given(regex = r#"^an executor with scope "execute"$"#)]
async fn executor(w: &mut Runs) {
    w.executor = Some(w.create(scopes("execute")).await);
}

#[given(regex = r#"^function "(charge|remind)" with code "v1", no trigger and no policy$"#)]
async fn charge(w: &mut Runs, name: String) {
    let builder = w.builder().await;
    let req = PutFunctionRequest {
        name,
        code: "v1".into(),
        ..PutFunctionRequest::default()
    };
    w.ops().put_function(&builder, req).await.unwrap();
}

// ---- Definitions ----

#[when(
    regex = r#"^the builder puts function "charge" with code "v1", trigger "order.placed" and 5 attempts$"#
)]
async fn put_charge(w: &mut Runs) {
    let builder = w.builder().await;
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        triggers: vec!["order.placed".into()],
        max_attempts: Some(5),
        ..PutFunctionRequest::default()
    };
    w.put = Some(w.ops().put_function(&builder, req).await);
}

/// As the step above, and it took: "charge" reads back as that definition.
#[given(
    regex = r#"^the builder put function "charge" with code "v1", trigger "order.placed" and 5 attempts$"#
)]
async fn charge_was_put(w: &mut Runs) {
    put_charge(w).await;
    assert!(w.put.take().expect("a put").unwrap().changed);
    let f = w.get("charge").await;
    assert_eq!(
        (f.code.as_str(), f.triggers.as_slice(), f.max_attempts),
        ("v1", ["order.placed".to_owned()].as_slice(), Some(5))
    );
}

#[then("the put reports a change")]
fn put_changed(w: &mut Runs) {
    let put = w.put.as_ref().expect("a put").as_ref().unwrap();
    assert!(put.changed);
}

#[then(
    regex = r#"^getting "charge" shows code "v1", trigger "order.placed", 5 attempts, no delays, and the builder's key as who put it$"#
)]
async fn got_charge(w: &mut Runs) {
    let builder = w.builder().await;
    let req = GetFunctionRequest {
        name: "charge".into(),
    };
    let f = w.ops().get_function(&builder, req).await.unwrap();
    let me = w.ops().whoami(&builder, WhoamiRequest {}).await.unwrap();
    assert_eq!((f.name.as_str(), f.code.as_str()), ("charge", "v1"));
    assert_eq!(f.triggers, ["order.placed"]);
    assert_eq!(f.max_attempts, Some(5));
    assert_eq!((f.first_delay_seconds, f.max_delay_seconds), (None, None));
    assert_eq!(
        f.put_by.to_string(),
        format!("key:{}", me.key_id.expect("a key's call"))
    );
    // What the put answered is what reads back.
    assert_eq!(
        Some(&f),
        w.put.as_ref().unwrap().as_ref().ok().map(|p| &p.function)
    );
}

#[given(regex = r#"^the builder put function "charge" with code "v1" and trigger "order.placed"$"#)]
async fn put_charge_once(w: &mut Runs) {
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        triggers: vec!["order.placed".into()],
        ..PutFunctionRequest::default()
    };
    w.first_put = Some(w.put_def(req).await.unwrap());
}

#[when("the builder puts the same definition again")]
async fn put_again(w: &mut Runs) {
    // A put that appended would be stamped later than the first.
    w.clock.step(1_000);
    let first = &w.first_put.as_ref().expect("a first put").function;
    let req = PutFunctionRequest {
        name: first.name.clone(),
        code: first.code.clone(),
        triggers: first.triggers.clone(),
        ..PutFunctionRequest::default()
    };
    w.put = Some(w.put_def(req).await);
}

#[then("the put reports no change")]
fn put_unchanged(w: &mut Runs) {
    let put = w.put.as_ref().expect("a put").as_ref().unwrap();
    assert!(!put.changed);
    assert_eq!(
        Some(&put.function),
        w.first_put.as_ref().map(|p| &p.function)
    );
}

#[then(r#"getting "charge" shows the first put's time"#)]
async fn first_time(w: &mut Runs) {
    let f = w.get("charge").await;
    let first = w.first_put.as_ref().unwrap().function.put_at;
    assert_eq!(f.put_at, first);
}

#[when(regex = r#"^the builder puts function "charge" with code "v2" and no trigger$"#)]
async fn put_v2(w: &mut Runs) {
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v2".into(),
        ..PutFunctionRequest::default()
    };
    w.put = Some(w.put_def(req).await);
}

#[when(regex = r#"^a client emits "([^"]+)"$"#)]
async fn emits(w: &mut Runs, name: String) {
    let req = EmitRequest {
        content_type: None,
        name,
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    w.emit(req).await;
}

#[then(regex = r#"^getting "charge" shows code "v2", no trigger and no number of attempts$"#)]
async fn got_v2(w: &mut Runs) {
    let f = w.get("charge").await;
    assert_eq!(f.code, "v2");
    assert_eq!(f.triggers, Vec::<String>::new());
    assert_eq!(
        (f.max_attempts, f.first_delay_seconds, f.max_delay_seconds),
        (None, None, None)
    );
}

/// No run of either label is due: an emit created none, and neither did a put.
#[then(regex = r#"^"charge" has no run$"#)]
async fn no_run(w: &mut Runs) {
    assert_eq!(w.executor_claims(&["charge@v1", "charge@v2"]).await, None);
}

#[when(regex = r"^the builder puts a function with (.+)$")]
async fn put_with(w: &mut Runs, what: String) {
    let base = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        ..PutFunctionRequest::default()
    };
    let trigger = what
        .strip_prefix("the trigger \"")
        .and_then(|t| t.strip_suffix('"'))
        .filter(|t| !t.contains('"'));
    let req = match what.as_str() {
        "an empty name" => PutFunctionRequest {
            name: String::new(),
            ..base
        },
        "a name of 129 bytes" => PutFunctionRequest {
            name: "x".repeat(129),
            ..base
        },
        r#"the name "a@b""# => PutFunctionRequest {
            name: "a@b".into(),
            ..base
        },
        "an empty code label" => PutFunctionRequest {
            code: String::new(),
            ..base
        },
        "11 triggers" => PutFunctionRequest {
            triggers: (0..11).map(|i| format!("order.e{i}")).collect(),
            ..base
        },
        r#"the trigger "order.placed" twice"# => PutFunctionRequest {
            triggers: vec!["order.placed".into(), "order.placed".into()],
            ..base
        },
        "0 attempts" => PutFunctionRequest {
            max_attempts: Some(0),
            ..base
        },
        "101 attempts" => PutFunctionRequest {
            max_attempts: Some(101),
            ..base
        },
        "a first delay above its longest delay" => PutFunctionRequest {
            first_delay_seconds: Some(61),
            max_delay_seconds: Some(60),
            ..base
        },
        other => match trigger {
            Some(t) => PutFunctionRequest {
                triggers: vec![t.into()],
                ..base
            },
            None => panic!("no such definition: {other}"),
        },
    };
    w.outcome = Some(w.put_def(req).await.map(drop));
}

#[then("it is refused as invalid")]
fn invalid(w: &mut Runs) {
    w.refused(ErrorKind::Invalid);
}

#[given(regex = r#"^20 functions are triggered by "order.placed"$"#)]
async fn twenty(w: &mut Runs) {
    for i in 1..=20 {
        let req = PutFunctionRequest {
            name: format!("f{i:02}"),
            code: "v1".into(),
            triggers: vec!["order.placed".into()],
            ..PutFunctionRequest::default()
        };
        w.put_def(req).await.unwrap();
    }
}

#[when(regex = r#"^the builder puts another function triggered by "order.placed"$"#)]
async fn another(w: &mut Runs) {
    let req = PutFunctionRequest {
        name: "late".into(),
        code: "v1".into(),
        triggers: vec!["order.placed".into()],
        ..PutFunctionRequest::default()
    };
    w.outcome = Some(w.put_def(req).await.map(drop));
}

#[then(regex = r#"^it is refused as resource exhausted, with a hint that names "([^"]+)"$"#)]
fn exhausted(w: &mut Runs, event: String) {
    let e = w.refused(ErrorKind::ResourceExhausted);
    assert_eq!(e.message, "an event name triggers at most 20 functions");
    let hint =
        format!("{event:?} triggers 20 other functions already: put 1 of them without it first");
    assert_eq!(e.hint, Some(hint));
}

#[then("putting one of the 20 again with new code succeeds")]
async fn one_again(w: &mut Runs) {
    let req = PutFunctionRequest {
        name: "f07".into(),
        code: "v2".into(),
        triggers: vec!["order.placed".into()],
        ..PutFunctionRequest::default()
    };
    let put = w.put_def(req).await.unwrap();
    assert!(put.changed);
    assert_eq!(w.get("f07").await.code, "v2");
}

#[given(regex = r#"^functions "c", "a" and "b" were put$"#)]
async fn three(w: &mut Runs) {
    for name in ["c", "a", "b"] {
        let req = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            ..PutFunctionRequest::default()
        };
        w.put_def(req).await.unwrap();
    }
}

#[when(regex = r"^the builder lists functions 2 at a time$")]
async fn lists(w: &mut Runs) {
    let builder = w.builder().await;
    let mut cursor = None;
    loop {
        let req = ListFunctionsRequest {
            limit: std::num::NonZeroU32::new(2),
            cursor,
        };
        let page = w.ops().list_functions(&builder, req).await.unwrap();
        w.pages
            .push(page.functions.into_iter().map(|f| f.name).collect());
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
        assert!(w.pages.len() < 10, "the pages end");
    }
}

#[then(regex = r#"^the pages are "a", "b" and then "c", with no page after it$"#)]
fn pages(w: &mut Runs) {
    assert_eq!(w.pages, [vec!["a", "b"], vec!["c"]]);
}

#[given(regex = r#"^a key with every scope but "(\w+)"$"#)]
async fn every_scope_but(w: &mut Runs, but: String) {
    let but: Scope = but.parse().unwrap();
    let all = [Scope::Read, Scope::Write, Scope::Admin, Scope::Execute];
    let held = all.into_iter().filter(|s| *s != but).collect();
    w.key = Some(w.create(held).await);
}

#[when(regex = r"^the key calls (.+)$")]
async fn key_calls(w: &mut Runs, operation: String) {
    let cx = call(w.key.as_ref().expect("a key"));
    let ops = w.ops();
    // Refused at admission, so what each request names does not matter.
    let lease = "0190b5f0-0000-7000-8000-000000000001.1".to_owned();
    let outcome = match operation.as_str() {
        "put a function" => {
            let req = PutFunctionRequest {
                name: "charge".into(),
                code: "v1".into(),
                ..PutFunctionRequest::default()
            };
            ops.put_function(&cx, req).await.map(drop)
        }
        "get a function" => {
            let req = GetFunctionRequest {
                name: "charge".into(),
            };
            ops.get_function(&cx, req).await.map(drop)
        }
        "list functions" => {
            let req = ListFunctionsRequest::default();
            ops.list_functions(&cx, req).await.map(drop)
        }
        "start a run" => {
            let req = StartRunRequest {
                function: "charge".into(),
                ..StartRunRequest::default()
            };
            ops.start_run(&cx, req).await.map(drop)
        }
        "get a run" => {
            let req = GetRunRequest {
                run_id: "0190b5f0-0000-7000-8000-000000000001".into(),
                ..GetRunRequest::default()
            };
            ops.get_run(&cx, req).await.map(drop)
        }
        "list runs" => {
            let req = ListRunsRequest::default();
            ops.list_runs(&cx, req).await.map(drop)
        }
        "claim a run" => w.claim(&cx, &["charge@v1"]).await.map(drop),
        "begin a step" => {
            let req = BeginStepRequest {
                lease,
                position: 1,
                name: "pay".into(),
                ..BeginStepRequest::default()
            };
            ops.begin_step(&cx, req).await.map(drop)
        }
        "complete a step" => {
            let req = CompleteStepRequest {
                lease,
                position: 1,
                output: None,
            };
            ops.complete_step(&cx, req).await.map(drop)
        }
        "fail a step" => ops
            .fail_step(&cx, step_fail(lease, 1, false))
            .await
            .map(drop),
        "fail a run" => ops.fail_run(&cx, body_fail(lease, false)).await.map(drop),
        "complete a run" => {
            let req = CompleteRunRequest {
                lease,
                steps: 0,
                output: None,
            };
            ops.complete_run(&cx, req).await.map(drop)
        }
        "heartbeat" => {
            let req = HeartbeatRequest {
                leases: vec![lease],
            };
            ops.heartbeat(&cx, req).await.map(drop)
        }
        "release a run" => {
            let req = ReleaseRunRequest { lease };
            ops.release_run(&cx, req).await.map(drop)
        }
        other => panic!("no such call: {other}"),
    };
    w.outcome = Some(outcome);
}

#[then(regex = r#"^it is refused as permission denied, with a hint that names "(\w+)"$"#)]
fn permission_denied(w: &mut Runs, scope: String) {
    let e = w.refused(ErrorKind::PermissionDenied);
    assert_eq!(e.message, format!("missing scope: {scope}"));
    let hint = e.hint.as_deref().unwrap_or_default();
    assert!(hint.contains(&format!("scope {scope}")), "{hint}");
}

// ---- Triggers ----

/// A put of "charge" at code "v1", triggered by `event`.
fn triggered_by(event: &str) -> PutFunctionRequest {
    PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        triggers: vec![event.into()],
        ..PutFunctionRequest::default()
    }
}

#[given(regex = r#"^function "charge" is triggered by "order.placed"$"#)]
async fn charge_triggered(w: &mut Runs) {
    assert!(
        w.put_def(triggered_by("order.placed"))
            .await
            .unwrap()
            .changed
    );
}

#[when(regex = r#"^the builder puts function "charge" triggered by "order.placed"$"#)]
async fn puts_charge_triggered(w: &mut Runs) {
    assert!(
        w.put_def(triggered_by("order.placed"))
            .await
            .unwrap()
            .changed
    );
}

fn keyed(key: &str) -> EmitRequest {
    EmitRequest {
        content_type: None,
        name: "order.placed".into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: Some(key.into()),
    }
}

#[given(regex = r#"^a client emitted "order.placed"$"#)]
async fn emitted(w: &mut Runs) {
    let req = EmitRequest {
        idempotency_key: None,
        ..keyed("")
    };
    assert!(!w.emit(req).await.duplicate);
}

#[given(regex = r#"^a client emitted "order.placed" with idempotency key "k-1"$"#)]
async fn emitted_keyed(w: &mut Runs) {
    assert!(!w.emit(keyed("k-1")).await.duplicate);
}

#[when(regex = r#"^the client emits "order.placed" with idempotency key "k-1" again$"#)]
async fn emits_keyed_again(w: &mut Runs) {
    w.emit(keyed("k-1")).await;
}

#[then("the answer is a duplicate")]
fn duplicate(w: &mut Runs) {
    let [first, again] = w.emitted.as_slice() else {
        panic!("two emits: {:?}", w.emitted);
    };
    assert!(again.duplicate);
    assert_eq!(again.event_id, first.event_id);
}

#[then(regex = r#"^"charge" has 1 run$"#)]
async fn one_run(w: &mut Runs) {
    let claims = w.claim_all().await;
    assert_eq!(claims.len(), 1, "{claims:?}");
}

#[when(
    regex = r#"^a client emits a batch of "order.placed", an invalid event, and "order.placed"$"#
)]
async fn emits_batch(w: &mut Runs) {
    let builder = w.builder().await;
    let item = |name: &str| EmitRequest {
        name: name.into(),
        ..keyed("")
    };
    let req = EmitBatchRequest {
        items: vec![
            EmitRequest {
                idempotency_key: None,
                ..item("order.placed")
            },
            EmitRequest {
                idempotency_key: None,
                ..item("order..placed")
            },
            EmitRequest {
                idempotency_key: None,
                ..item("order.placed")
            },
        ],
    };
    let answer = w.ops().emit_batch(&builder, req).await.unwrap();
    let [first, refused, last] = answer.items.as_slice() else {
        panic!("three items: {answer:?}");
    };
    assert_eq!(
        refused.as_ref().map_err(|e| e.kind),
        Err(ErrorKind::Invalid)
    );
    for item in [first, last] {
        let item = item.as_ref().unwrap();
        assert!(!item.duplicate);
        w.emitted.push(item.clone());
    }
}

#[then(regex = r#"^"charge" has 2 runs, one for each stored event$"#)]
async fn two_runs(w: &mut Runs) {
    let claims = w.claim_all().await;
    let events: Vec<_> = claims
        .iter()
        .map(|c| c.event.as_ref().expect("a triggered run's event").event_id)
        .collect();
    let stored: Vec<_> = w.emitted.iter().map(|e| e.event_id).collect();
    assert_eq!(events, stored);
}

#[given(
    regex = r#"^a client emitted "order.placed" with data (.+), metadata (.+), version 3 and idempotency key "k-1"$"#
)]
async fn emitted_whole(w: &mut Runs, data: String, metadata: String) {
    let req = EmitRequest {
        data: Some(data.into_bytes()),
        metadata: Some(metadata.into_bytes()),
        version: Some(3),
        ..keyed("k-1")
    };
    assert!(!w.emit(req).await.duplicate);
}

#[when(regex = r#"^an executor claims a run of "charge"$"#)]
async fn claims_charge(w: &mut Runs) {
    let claim = w.executor_claims(&["charge@v1"]).await;
    w.claim = Some(Ok(claim));
}

#[then(
    "the claim holds that event, with its ID, data as sent, metadata, version, key, time and emitter"
)]
async fn claim_holds_event(w: &mut Runs) {
    let claim = w.claim.clone().expect("a claim").unwrap().expect("a run");
    let event = claim.event.expect("the event");
    let sent = w.sent.clone().expect("an emit");
    let builder = w.builder().await;
    let me = w.ops().whoami(&builder, WhoamiRequest {}).await.unwrap();
    assert_eq!(event.event_id, w.emitted[0].event_id);
    assert_eq!(event.name, sent.name);
    assert_eq!(Some(event.data), sent.data, "byte for byte");
    assert_eq!(event.metadata, sent.metadata);
    assert_eq!(Some(event.version), sent.version);
    assert_eq!(event.idempotency_key, sent.idempotency_key);
    assert_eq!(event.time, Timestamp::from_millis(T));
    assert_eq!(
        event.emitted_by.to_string(),
        format!("key:{}", me.key_id.expect("a key's call"))
    );
    assert_eq!(claim.input, None, "a triggered run has no input");
}

// ---- Claiming ----

#[given(regex = r#"^a run of "charge" was started$"#)]
async fn started(w: &mut Runs) {
    w.start().await;
}

#[given("it reads as queued, due at once, created by the key that started it")]
async fn reads_queued(w: &mut Runs) {
    let run = w.run().await;
    let builder = w.builder().await;
    let me = w.ops().whoami(&builder, WhoamiRequest {}).await.unwrap();
    assert_eq!(run.status, RunStatus::Queued);
    assert_eq!(run.due_at, Some(run.created_at), "due at once");
    assert_eq!(
        run.created_by.to_string(),
        format!("key:{}", me.key_id.expect("a key's call"))
    );
    assert_eq!((run.execution, run.lease_until), (0, None));
    assert_eq!(run.input.as_deref(), Some(b"null".as_slice()));
}

#[when(regex = r"^the executor claims it and completes it with output (.+)$")]
async fn claims_and_completes(w: &mut Runs, output: String) {
    w.claim_it().await;
    let req = CompleteRunRequest {
        lease: w.lease.clone().unwrap(),
        steps: 0,
        output: Some(output.into_bytes()),
    };
    let end = w.ops().complete_run(&w.executor(), req).await.unwrap();
    assert_eq!(Some(end.run_id.to_string()), w.run_id);
    assert_eq!(end.status, RunStatus::Completed);
}

#[then(regex = r"^the run reads as completed with output (.+), 0 steps and execution 1$")]
async fn reads_completed(w: &mut Runs, output: String) {
    let run = w.run().await;
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.output, Some(output.into_bytes()), "byte for byte");
    assert_eq!((run.steps, run.execution), (0, 1));
    assert!(run.ended_at.is_some_and(|t| t >= run.created_at));
    assert_eq!((run.lease_until, run.due_at), (None, None));
}

#[given(regex = r#"^the builder put "charge" with code "v2" and started another run$"#)]
async fn v2_and_another(w: &mut Runs) {
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v2".into(),
        ..PutFunctionRequest::default()
    };
    assert!(w.put_def(req).await.unwrap().changed);
    let builder = w.builder().await;
    let req = StartRunRequest {
        function: "charge".into(),
        ..StartRunRequest::default()
    };
    let started = w.ops().start_run(&builder, req).await.unwrap();
    w.other_run = Some(started.run_id.to_string());
}

#[when(regex = r#"^an executor of "charge@v2" claims without waiting, twice$"#)]
async fn claims_v2_twice(w: &mut Runs) {
    for _ in 0..2 {
        let claim = w.executor_claims(&["charge@v2"]).await;
        w.claims.push(claim);
    }
}

#[then("the first claim is the second run, and the second claim is empty")]
fn first_is_second(w: &mut Runs) {
    let [first, second] = w.claims.as_slice() else {
        panic!("two claims: {:?}", w.claims);
    };
    let first = first.as_ref().expect("a claim");
    assert_eq!(Some(first.lease.run.to_string()), w.other_run);
    assert_eq!(
        (first.function.as_str(), first.code.as_str()),
        ("charge", "v2")
    );
    assert_eq!(second, &None);
}

#[then(regex = r#"^an executor of "charge@v1" claims the first run$"#)]
async fn v1_claims_first(w: &mut Runs) {
    let claim = w.executor_claims(&["charge@v1"]).await.expect("a claim");
    assert_eq!(Some(claim.lease.run.to_string()), w.run_id);
    assert_eq!(claim.code, "v1");
}

#[when(regex = r#"^the executor claims "([^"]+)" without waiting$"#)]
async fn claims_pair(w: &mut Runs, pair: String) {
    w.before = Some(w.run().await);
    w.claim = Some(w.claim(&w.executor(), &[&pair]).await);
}

/// Before a waiting claim's next 5 s reading, with 1 s to spare: a loaded CI runner has taken
/// 2.27 s over a 1 s wait, so a tighter bound fails runs where nothing is wrong.
const SOONER_THAN_A_READING: Duration = Duration::from_secs(4);

#[then("its claim is empty")]
async fn claim_empty(w: &mut Runs) {
    let claim = w.claim.as_ref().expect("a claim");
    assert_eq!(claim, &Ok(None));
    // Nothing changed, unless the claim failed the run (EXE-035, whose next step reads it).
    if let Some(before) = w.before.as_ref() {
        assert_eq!(&w.run().await, before);
    }
    if let Some(took) = w.took {
        // It waited at least what it asked for, and ended before the next 5 s reading.
        let asked = Duration::from_secs(1);
        assert!(
            asked <= took && took < SOONER_THAN_A_READING,
            "took {took:?}, asked {asked:?}"
        );
    }
}

#[given(regex = r#"^a run of "charge" was started and the executor claimed it$"#)]
async fn started_and_claimed(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
}

#[when("another executor claims without waiting")]
async fn another_claims(w: &mut Runs) {
    w.another_claims().await;
}

#[then("the run reads as running with a lease deadline")]
async fn running_with_deadline(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!((run.status, run.execution), (RunStatus::Running, 1));
    // Claimed at the clock's reading, for the default 60 seconds.
    let deadline = Timestamp::from_millis(w.clock.now().as_millis() + 60_000);
    assert_eq!(run.lease_until, Some(deadline));
}

// ---- Steps and replay ----

#[given(
    regex = r#"^an execution completed step 1 "reserve" with output (.+) and then released its run$"#
)]
async fn completed_and_released(w: &mut Runs, output: String) {
    w.start().await;
    w.claim_it().await;
    let (cx, lease) = (w.executor(), w.lease.clone().unwrap());
    let begun = w.begin(&cx, &lease, 1, "reserve").await;
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    let req = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(output.into_bytes()),
    };
    w.ops().complete_step(&cx, req).await.unwrap();
    w.release(&cx, &lease).await.unwrap();
}

#[when(regex = r#"^another execution begins step (\d+) "([^"]+)"$"#)]
async fn another_begins(w: &mut Runs, position: u32, name: String) {
    let lease = w.another_execution(2).await;
    let another = w.another().await;
    w.begun = Some(w.begin(&another, &lease, position, &name).await);
}

#[then(regex = r"^the engine answers completed, with (.+) byte for byte$")]
fn answers_recorded(w: &mut Runs, output: String) {
    let output = output.into_bytes();
    let begun = w.begun.as_ref().expect("a begin");
    assert_eq!(begun, &BeginStepResponse::Completed { output });
}

#[then(regex = r#"^beginning step (\d+) "([^"]+)" answers run$"#)]
async fn next_step_runs(w: &mut Runs, position: u32, name: String) {
    let (cx, lease) = (w.another().await, w.lease.clone().unwrap());
    let begun = w.begin(&cx, &lease, position, &name).await;
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
}

#[given(regex = r#"^an execution began step 1 "([^"]+)"( as once)?( and released its run)?$"#)]
async fn began(w: &mut Runs, name: String, once: String, released: String) {
    w.start().await;
    w.claim_it().await;
    let (cx, lease) = (w.executor(), w.lease.clone().unwrap());
    let req = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name,
        once: !once.is_empty(),
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let at = w.clock.now();
    let begun = w.ops().begin_step(&cx, req).await.unwrap();
    let BeginStepResponse::Run {
        attempt: 1,
        timeout_at,
    } = begun
    else {
        panic!("run: {begun:?}");
    };
    w.timeouts.began(at, timeout_at);
    if !released.is_empty() {
        w.release(&cx, &lease).await.unwrap();
    }
}

#[given(
    regex = r#"^(?:an execution|the execution) completed step 1 "reserve"(?: with output 1)?$"#
)]
async fn completed_one(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
}

#[given(regex = r#"^an execution completed steps 1 "reserve" and 2 "pay" and released its run$"#)]
async fn completed_two(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
    w.completes(2, "pay", b"2").await;
    let lease = w.lease.clone().unwrap();
    w.release(&w.executor(), &lease).await.unwrap();
}

#[given(
    regex = r#"^an execution completed step 1 "reserve", began step 2 "pay" and released its run$"#
)]
async fn completed_one_began_two(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
    let lease = w.lease.clone().unwrap();
    let begun = w.begin(&w.executor(), &lease, 2, "pay").await;
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    w.release(&w.executor(), &lease).await.unwrap();
}

#[given("an execution completed 1,000 steps")]
async fn completed_1000(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    for p in 1..=1_000 {
        w.completes(p, "s", b"1").await;
    }
}

#[when(
    regex = r#"^an execution completes steps 1, 2 and 3, each named "fetch", with outputs 10, 20 and 30$"#
)]
async fn completes_three(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    for (p, output) in [(1, b"10"), (2, b"20"), (3, b"30")] {
        w.completes(p, "fetch", output).await;
    }
}

#[when("another execution replays them")]
async fn replays_three(w: &mut Runs) {
    let lease = w.lease.clone().unwrap();
    w.release(&w.executor(), &lease).await.unwrap();
    let lease = w.another_execution(2).await;
    let another = w.another().await;
    w.replayed.clear();
    for p in 1..=3 {
        let begun = w.begin(&another, &lease, p, "fetch").await;
        w.replayed.push(begun);
    }
}

#[then("it is answered 10, 20 and 30")]
fn answered_three(w: &mut Runs) {
    let outputs: [&[u8]; 3] = [b"10", b"20", b"30"];
    let answers: Vec<_> = outputs
        .iter()
        .map(|o| BeginStepResponse::Completed { output: o.to_vec() })
        .collect();
    assert_eq!(w.replayed, answers);
}

#[when(regex = r#"^it begins step (\d+) "([^"]*)"$"#)]
async fn it_begins(w: &mut Runs, position: u32, name: String) {
    let (cx, lease) = (w.executor(), w.lease.clone().unwrap());
    let req = BeginStepRequest {
        lease,
        position,
        name,
        ..BeginStepRequest::default()
    };
    let begun = w.ops().begin_step(&cx, req).await;
    w.begun = begun.as_ref().ok().cloned();
    w.outcome = Some(begun.map(drop));
}

#[when(regex = r"^it completes step (\d+)$")]
async fn it_completes_step(w: &mut Runs, position: u32) {
    let (cx, lease) = (w.executor(), w.lease.clone().unwrap());
    let req = CompleteStepRequest {
        lease,
        position,
        output: Some(b"1".to_vec()),
    };
    w.outcome = Some(w.ops().complete_step(&cx, req).await.map(drop));
}

#[then("completing the run is refused as invalid")]
async fn completing_invalid(w: &mut Runs) {
    let (cx, lease) = (w.executor(), w.lease.clone().unwrap());
    let req = CompleteRunRequest {
        lease,
        steps: 1,
        output: None,
    };
    let e = w.ops().complete_run(&cx, req).await.unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, "step 1 is open")
    );
}

#[then("completing step 1 with output 1 is answered completed")]
async fn completing_step_1(w: &mut Runs) {
    let (cx, lease) = (w.executor(), w.lease.clone().unwrap());
    let req = CompleteStepRequest {
        lease,
        position: 1,
        output: Some(b"1".to_vec()),
    };
    let completed = w.ops().complete_step(&cx, req).await.unwrap();
    let output = b"1".to_vec();
    assert_eq!(completed, CompleteStepResponse::Completed { output });
}

#[when("another execution replays step 1 and completes the run after 1 step")]
async fn replays_one_and_completes(w: &mut Runs) {
    let lease = w.another_execution(2).await;
    let another = w.another().await;
    let begun = w.begin(&another, &lease, 1, "reserve").await;
    let output = b"1".to_vec();
    assert_eq!(begun, BeginStepResponse::Completed { output });
    let req = CompleteRunRequest {
        lease,
        steps: 1,
        output: None,
    };
    let end = w.ops().complete_run(&another, req).await.unwrap();
    w.begun = Some(BeginStepResponse::Ended(end));
}

#[then("the engine answers run")]
fn answers_run(w: &mut Runs) {
    assert_eq!(
        w.begun,
        Some(BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        })
    );
}

/// `ended` carries the run's ID, its status and its error, as the run reads.
#[then("the engine answers ended")]
async fn answers_ended(w: &mut Runs) {
    let run = w.run().await;
    let end = match (&w.begun, &w.ended) {
        (Some(BeginStepResponse::Ended(end)), _) | (_, Some(end)) => end,
        other => panic!("expected ended, got {other:?}"),
    };
    assert_eq!(
        (end.run_id, end.status, &end.error),
        (run.run_id, RunStatus::Failed, &run.error)
    );
}

#[then(regex = r#"^the run reads as failed with "(ironflowx\.(?:step_order|too_many_steps))"$"#)]
async fn failed_with(w: &mut Runs, code: String) {
    let run = w.run().await;
    let error = run.error.expect("an error");
    assert_eq!((run.status, error.code), (RunStatus::Failed, Some(code)));
    assert_eq!((run.lease_until, run.ended_at), (None, Some(w.clock.now())));
}

#[then(
    regex = r#"^the run reads as failed with "ironflowx.step_order", naming position 1, "reserve" and "pay"$"#
)]
async fn failed_naming_both(w: &mut Runs) {
    let run = w.run().await;
    let error = RunError {
        code: Some("ironflowx.step_order".into()),
        message: r#"step 1 is "reserve", not "pay""#.into(),
        step: Some(StepRef {
            position: 1,
            name: "reserve".into(),
        }),
    };
    assert_eq!((run.status, run.error), (RunStatus::Failed, Some(error)));
}

#[then(regex = r#"^the engine answers failed with "ironflowx.unknown_outcome"$"#)]
fn answers_unknown_outcome(w: &mut Runs) {
    let error = RunError {
        code: Some("ironflowx.unknown_outcome".into()),
        message:
            r#"step 1 "email" is once, and an earlier execution began it with no outcome recorded"#
                .into(),
        step: Some(StepRef {
            position: 1,
            name: "email".into(),
        }),
    };
    assert_eq!(w.begun, Some(BeginStepResponse::Failed { error }));
}

#[then("a third execution, after a release, is answered the same failure for step 1")]
async fn third_execution(w: &mut Runs) {
    let another = w.another().await;
    let lease = w.lease.clone().unwrap();
    w.release(&another, &lease).await.unwrap();
    let lease = w.another_execution(3).await;
    let req = BeginStepRequest {
        lease,
        position: 1,
        name: "email".into(),
        once: true,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let begun = w.ops().begin_step(&another, req).await.unwrap();
    assert_eq!(Some(begun), w.begun);
}

#[given(regex = r#"^runs 1, 2 and 3 of "charge" were started in that order$"#)]
async fn three_started(w: &mut Runs) {
    for _ in 0..3 {
        w.start().await;
    }
}

#[when("the executor claims three times")]
async fn claims_three_times(w: &mut Runs) {
    let mut got = Vec::new();
    for _ in 0..3 {
        let claim = w.claim(&w.executor(), &["charge@v1"]).await.unwrap();
        got.push(claim.expect("a due run").lease.run.to_string());
    }
    w.claimed = got;
}

#[then("it gets runs 1, 2 and 3")]
fn got_in_order(w: &mut Runs) {
    assert_eq!(w.claimed, w.started);
}

#[given(regex = r#"^the executor is waiting on a claim of "charge"$"#)]
fn waiting(w: &mut Runs) {
    // The claim is sent with the start, in the next step, so that the two run at once.
    w.waiting = true;
}

/// The claim sends no wait, so it uses the default 20 s wait, the longest a claim may ask (D90).
/// The run is started once the engine clock has told of the claim's admission and its read, so the
/// claim has found nothing and waits. The step checks that the claim returns that run, and times
/// nothing: the first thing a woken claim does that a test can see is its next reading of the
/// clock, which comes after its read's query, and a loaded machine can make that query take
/// longer than the 5 s that a claim that missed the commit sleeps (architecture.md, "Waiting").
/// `ironflowx-operations`' `claims.rs` times the wake:
/// `a_waiting_claim_takes_the_run_an_emit_creates` for an emit after the claim's read found
/// nothing, and `a_commit_between_the_read_and_the_wait_wakes_the_claim` for a commit between the
/// read and the wait. The start's fold must come before the claim's last read, at the end of its
/// wait: in 1000 runs at P=20 on a loaded Mac, and 1000 in Linux, the claim's read, the start's
/// write and its fold took less than 15 s together.
#[when(regex = r#"^the builder starts "charge"$"#)]
async fn builder_starts(w: &mut Runs) {
    assert!(w.waiting, "a waiting claim");
    let builder = w.builder().await;
    let (ops, executor) = (w.ops(), w.executor());
    let req = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        ..ClaimRunRequest::default()
    };
    let (tx, readings) = std::sync::mpsc::channel();
    *w.told.lock().unwrap() = Some(tx);
    let (claim, run_id) = {
        let mut claim = std::pin::pin!(ops.claim_run(&executor, req));
        // Its admission and its read, through either adapter: it found nothing and waits.
        let mut read = 0;
        while read < 2 {
            tokio::select! {
                biased;
                early = &mut claim => panic!("the claim answered before a run existed: {early:?}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
            read += readings.try_iter().count();
        }
        let req = StartRunRequest {
            function: "charge".into(),
            ..StartRunRequest::default()
        };
        let (claim, started) = tokio::join!(claim, ops.start_run(&builder, req));
        (claim, started.unwrap().run_id.to_string())
    };
    w.run_id = Some(run_id);
    w.claim = Some(claim);
}

#[then("the claim returns that run")]
fn claim_returns_it(w: &mut Runs) {
    let claim = w.claim.as_ref().expect("a claim").as_ref().unwrap();
    let claim = claim.as_ref().expect("a run");
    assert_eq!(Some(claim.lease.run.to_string()), w.run_id);
    assert_eq!(claim.lease.execution, 1);
}

#[when(regex = r#"^the executor claims "charge" and waits 1 second$"#)]
async fn claims_waiting_a_second(w: &mut Runs) {
    let req = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        wait_seconds: Some(1),
        ..ClaimRunRequest::default()
    };
    let at = std::time::Instant::now();
    w.claim = Some(w.ops().claim_run(&w.executor(), req).await);
    w.took = Some(at.elapsed());
}

#[when(regex = r"^the executor claims with (.+)$")]
async fn claims_with(w: &mut Runs, what: String) {
    let pair = |n| format!("f{n}@v1");
    let mut req = ClaimRunRequest {
        functions: vec!["charge@v1".into()],
        wait_seconds: Some(0),
        ..ClaimRunRequest::default()
    };
    match what.as_str() {
        "no function" => req.functions.clear(),
        "101 functions" => req.functions = (0..101).map(pair).collect(),
        r#"the function "charge""# => req.functions = vec!["charge".into()],
        "a lease of 9 seconds" => req.lease_seconds = Some(9),
        "a lease of 901 seconds" => req.lease_seconds = Some(901),
        "a wait of 21 seconds" => req.wait_seconds = Some(21),
        other => panic!("no such claim: {other}"),
    }
    w.outcome = Some(w.ops().claim_run(&w.executor(), req).await.map(drop));
}

// ---- Leases and the fence ----

#[given("the executor claimed a run")]
async fn claimed_a_run(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
}

#[when("an executor with another key completes that run")]
async fn another_completes(w: &mut Runs) {
    w.another = Some(w.create(scopes("execute")).await);
    let cx = call(w.another.as_ref().unwrap());
    let req = CompleteRunRequest {
        lease: w.lease.clone().unwrap(),
        steps: 0,
        output: None,
    };
    w.outcome = Some(w.ops().complete_run(&cx, req).await.map(drop));
}

#[then("it is refused as a conflict")]
fn conflict(w: &mut Runs) {
    let (reason, hint) = match w.subject {
        // A start key another function's run holds (O18).
        "function" => (Some("idempotency_key_other_function"), "use another key"),
        _ => (None, "another key holds this lease"),
    };
    let e = w.refused(ErrorKind::Conflict);
    assert_eq!(
        (e.reason.as_deref(), e.hint.as_deref()),
        (reason, Some(hint))
    );
    assert!(!e.kind.retryable());
}

#[then("the run reads as running")]
async fn reads_running(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.execution, run.output),
        (RunStatus::Running, 1, None)
    );
}

#[given(regex = r#"^an execution of a 10 second lease began step 1 "pay"$"#)]
async fn ten_second_lease_began(w: &mut Runs) {
    w.start().await;
    let claim = w.claim_for(&w.executor(), &["charge@v1"], Some(10)).await;
    let lease = claim.unwrap().expect("a due run").lease.to_string();
    let begun = w.begin(&w.executor(), &lease, 1, "pay").await;
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    w.lease = Some(lease);
}

#[given("its deadline passed and another executor claimed the run")]
async fn superseded(w: &mut Runs) {
    w.clock.step(10_000);
    let another = w.another().await;
    let claim = w.claim(&another, &["charge@v1"]).await.unwrap();
    assert_eq!(claim.expect("a lapsed lease is taken").lease.execution, 2);
    w.before = Some(w.run().await);
}

#[when(regex = r"^the first execution (.+)$")]
async fn first_execution(w: &mut Runs, call: String) {
    let (cx, lease) = (w.executor(), w.lease.clone().unwrap());
    let ops = w.ops();
    let outcome = match call.as_str() {
        "begins step 1" => {
            let req = BeginStepRequest {
                lease,
                position: 1,
                name: "pay".into(),
                ..BeginStepRequest::default()
            };
            ops.begin_step(&cx, req).await.map(drop)
        }
        "completes step 1" => {
            let req = CompleteStepRequest {
                lease,
                position: 1,
                output: None,
            };
            ops.complete_step(&cx, req).await.map(drop)
        }
        "completes the run" => {
            let req = CompleteRunRequest {
                lease,
                steps: 1,
                output: None,
            };
            ops.complete_run(&cx, req).await.map(drop)
        }
        "fails step 1" => ops
            .fail_step(&cx, step_fail(lease, 1, false))
            .await
            .map(drop),
        "fails the run" => ops.fail_run(&cx, body_fail(lease, false)).await.map(drop),
        "releases the run" => w.release(&cx, &lease).await.map(drop),
        other => panic!("no such call: {other}"),
    };
    w.outcome = Some(outcome);
}

#[then("it is refused as a conflict, with a hint to stop")]
fn conflict_stop(w: &mut Runs) {
    let e = w.refused(ErrorKind::Conflict);
    let stop = "this execution was superseded: stop working on this run";
    assert_eq!(e.hint.as_deref(), Some(stop));
}

#[then("the run is as it was")]
async fn as_it_was(w: &mut Runs) {
    assert_eq!(Some(w.run().await), w.before);
}

#[given("the executor claimed runs 1 and 2 with 10 second leases")]
async fn claimed_two(w: &mut Runs) {
    w.start().await;
    let first = w.run_id.clone();
    w.start().await;
    w.other_run = w.run_id.replace(first.unwrap());
    for _ in 0..2 {
        let claim = w.claim_for(&w.executor(), &["charge@v1"], Some(10)).await;
        w.leases
            .push(claim.unwrap().expect("a due run").lease.to_string());
    }
}

#[when("8 seconds pass, and it heartbeats run 1 only, and 4 seconds pass")]
async fn heartbeats_run_1(w: &mut Runs) {
    w.clock.step(8_000);
    let req = HeartbeatRequest {
        leases: vec![w.leases[0].clone()],
    };
    let beat = w.ops().heartbeat(&w.executor(), req).await.unwrap();
    let renewed = Timestamp::from_millis(w.clock.now().as_millis() + 10_000);
    assert_eq!(beat.results, [Ok(renewed)]);
    w.clock.step(4_000);
}

#[when("another executor claims without waiting, twice")]
async fn another_claims_twice(w: &mut Runs) {
    let another = w.another().await;
    for _ in 0..2 {
        let claim = w.claim(&another, &["charge@v1"]).await.unwrap();
        w.claims.push(claim);
    }
}

#[then("the first claim is run 2, and the second claim is empty")]
fn first_is_run_2(w: &mut Runs) {
    let [first, second] = w.claims.as_slice() else {
        panic!("two claims: {:?}", w.claims);
    };
    let first = first.as_ref().expect("a claim");
    assert_eq!(Some(first.lease.run.to_string()), w.other_run);
    assert_eq!(first.lease.execution, 2);
    assert_eq!(second, &None);
}

#[given("the executor claimed run 1 and released run 2")]
async fn claimed_one_released_two(w: &mut Runs) {
    claimed_two(w).await;
    let released = w.leases[1].clone();
    w.release(&w.executor(), &released).await.unwrap();
}

/// A second passes first, so a renewal moves the deadline.
#[when("it heartbeats both")]
async fn heartbeats_both(w: &mut Runs) {
    w.clock.step(1_000);
    let req = HeartbeatRequest {
        leases: w.leases.clone(),
    };
    w.beat = Some(w.ops().heartbeat(&w.executor(), req).await.unwrap());
}

#[then("run 1 is renewed and run 2 is a conflict")]
async fn renewed_and_conflict(w: &mut Runs) {
    let run = w.run().await;
    let beat = w.beat.as_ref().expect("a heartbeat");
    let [renewed, refused] = beat.results.as_slice() else {
        panic!("two results: {beat:?}");
    };
    // The Given claims with 10 second leases.
    let until = Timestamp::from_millis(w.clock.now().as_millis() + 10_000);
    assert_eq!((renewed, run.lease_until), (&Ok(until), Some(until)));
    let e = refused.as_ref().unwrap_err();
    let over = (ErrorKind::Conflict, Some("this execution is over"));
    assert_eq!((e.kind, e.hint.as_deref()), over);
}

#[given(regex = r#"^a run of "charge" lost 9 leases in a row with no step outcome$"#)]
async fn lost_nine(w: &mut Runs) {
    w.start().await;
    let claim = w.claim_for(&w.executor(), &["charge@v1"], Some(10)).await;
    claim.unwrap().expect("a due run");
    let another = w.another().await;
    for _ in 0..9 {
        w.clock.step(10_000);
        let claim = w.claim_for(&another, &["charge@v1"], Some(10)).await;
        claim.unwrap().expect("a lapsed lease is taken");
    }
    let run = w.run().await;
    assert_eq!((run.lost_leases, run.execution), (9, 10));
}

#[when("the tenth lapses and an executor claims without waiting")]
async fn tenth_lapses(w: &mut Runs) {
    w.clock.step(10_000);
    w.before = None;
    w.claim = Some(w.claim(&w.executor(), &["charge@v1"]).await);
}

#[then(r#"the run reads as failed with "ironflowx.executor_lost""#)]
async fn failed_executor_lost(w: &mut Runs) {
    let run = w.run().await;
    let code = run.error.and_then(|e| e.code);
    assert_eq!(
        (run.status, code.as_deref()),
        (RunStatus::Failed, Some("ironflowx.executor_lost"))
    );
    // Its count reads 10, its execution number is unchanged, and it ended at the claim.
    assert_eq!(
        (run.lost_leases, run.execution, run.lease_until),
        (10, 10, None)
    );
    assert_eq!(run.ended_at, Some(w.clock.now()));
}

#[when("30 seconds pass and it completes step 1 with output 1")]
async fn late_completion(w: &mut Runs) {
    w.clock.step(30_000);
    let req = CompleteStepRequest {
        lease: w.lease.clone().unwrap(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    w.completed = Some(w.ops().complete_step(&w.executor(), req).await.unwrap());
}

#[then("the engine answers completed")]
fn answers_completed(w: &mut Runs) {
    let output = b"1".to_vec();
    let completed = w.completed.as_ref().expect("a completion");
    assert_eq!(completed, &CompleteStepResponse::Completed { output });
}

#[then("its lease has a new deadline")]
async fn new_deadline(w: &mut Runs) {
    let run = w.run().await;
    let renewed = Timestamp::from_millis(w.clock.now().as_millis() + 10_000);
    assert_eq!(
        (run.status, run.lease_until),
        (RunStatus::Running, Some(renewed))
    );
}

#[given(regex = r#"^function "charge" with (\d+) attempts?$"#)]
async fn charge_attempts(w: &mut Runs, attempts: u32) {
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        max_attempts: Some(attempts),
        ..PutFunctionRequest::default()
    };
    w.put_def(req).await.unwrap();
}

#[given(regex = r#"^the executor claimed a run with a 10 second lease and began step 1 "pay"$"#)]
async fn claimed_ten_and_began(w: &mut Runs) {
    ten_second_lease_began(w).await;
}

#[when("10 seconds pass and another executor claims")]
async fn lapses_and_another_claims(w: &mut Runs) {
    w.clock.step(10_000);
    w.another_claims().await;
}

#[then(r#"it gets that run, execution 2, and beginning step 1 "pay" answers run"#)]
async fn gets_it_and_runs(w: &mut Runs) {
    gets_it(w);
    let claim = w.claim.clone().unwrap().unwrap().unwrap();
    let lease = claim.lease.to_string();
    let another = w.another().await;
    let begun = w.begin(&another, &lease, 1, "pay").await;
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
}

#[then("the run reads as having lost 1 lease")]
async fn lost_one(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (
            run.lost_leases,
            run.execution,
            run.error,
            run.step.as_deref()
        ),
        (1, 2, None, Some("pay"))
    );
}

#[given("the executor claimed a run and released it")]
async fn claimed_and_released(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    let lease = w.lease.clone().unwrap();
    w.release(&w.executor(), &lease).await.unwrap();
}

#[then("it gets that run, execution 2")]
fn gets_it(w: &mut Runs) {
    let claim = w.claim.as_ref().expect("a claim").as_ref().unwrap();
    let claim = claim.as_ref().expect("the released run is due at once");
    assert_eq!(Some(claim.lease.run.to_string()), w.run_id);
    assert_eq!(claim.lease.execution, 2);
}

#[then("the run reads as having lost no lease and failed no attempt")]
async fn nothing_counted(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.lost_leases, run.body_failures, run.error),
        (0, 0, None)
    );
}

#[when(regex = r"^the executor completes the run of lease (.+)$")]
async fn completes_lease(w: &mut Runs, lease: String) {
    let lease = match lease.as_str() {
        "built: an unknown run, execution 1" => {
            let run = "0190b5f0-0000-7000-8000-000000000999".parse().unwrap();
            Lease { run, execution: 1 }.to_string()
        }
        quoted => serde_json::from_str(quoted).expect("a quoted lease"),
    };
    let req = CompleteRunRequest {
        lease,
        steps: 0,
        output: None,
    };
    w.outcome = Some(w.ops().complete_run(&w.executor(), req).await.map(drop));
}

#[then("it is refused as not found")]
fn not_found(w: &mut Runs) {
    let e = w.refused(ErrorKind::NotFound);
    assert_eq!(e.message, format!("{} not found", w.subject));
}

// ---- Starting a run ----

impl Runs {
    /// The builder puts `name` at code "v1" with `triggers`.
    async fn put_named(&mut self, name: &str, triggers: &[&str]) {
        let req = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            triggers: triggers.iter().map(|t| (*t).to_owned()).collect(),
            ..PutFunctionRequest::default()
        };
        assert!(self.put_def(req).await.unwrap().changed);
    }

    /// The builder starts `function` with `input` and `key`: the call's outcome, and what it
    /// answered, for the steps that follow.
    async fn start_with(&mut self, function: &str, input: Option<Vec<u8>>, key: Option<&str>) {
        let builder = self.builder().await;
        let req = StartRunRequest {
            function: function.into(),
            input,
            idempotency_key: key.map(str::to_owned),
        };
        self.subject = "function";
        let answer = self.ops().start_run(&builder, req).await;
        self.outcome = Some(answer.as_ref().map(drop).map_err(Clone::clone));
        self.start = answer.ok();
    }

    /// Every run `req` lists, page by page, 2 at a time: each page but the last full and with
    /// `next`, the last without it, every page after the first not empty, and at most 10 pages.
    async fn list_all(&mut self, mut req: ListRunsRequest) -> Vec<RunSummary> {
        let builder = self.builder().await;
        req.limit = std::num::NonZeroU32::new(2);
        let mut runs = Vec::new();
        for _ in 0..10 {
            let page = self.ops().list_runs(&builder, req.clone()).await.unwrap();
            let len = page.runs.len();
            // A page reached by a cursor holds a run: a full last page carries none.
            assert!(
                req.cursor.is_none() || len > 0,
                "an empty page after a cursor"
            );
            runs.extend(page.runs);
            match page.next {
                Some(next) => {
                    assert_eq!(len, 2, "a page with next is full");
                    req.cursor = Some(next);
                }
                None => {
                    assert!(len <= 2, "a page holds at most its limit");
                    return runs;
                }
            }
        }
        panic!("the pages end within 10: {runs:?}");
    }
}

/// A JSON string of exactly `n` bytes.
fn json_of(n: usize) -> Vec<u8> {
    format!("\"{}\"", "a".repeat(n - 2)).into_bytes()
}

#[given(
    regex = r#"^functions "charge" and "notify" are triggered by "order.placed", and "audit" by "order.paid"$"#
)]
async fn three_triggered(w: &mut Runs) {
    w.put_named("charge", &["order.placed"]).await;
    w.put_named("notify", &["order.placed"]).await;
    w.put_named("audit", &["order.paid"]).await;
}

#[then(
    regex = r#"^listing runs of that event shows one queued run of "charge" and one of "notify"$"#
)]
async fn listed_of_event(w: &mut Runs) {
    let [emitted] = w.emitted.as_slice() else {
        panic!("one emit: {:?}", w.emitted);
    };
    let event = emitted.event_id;
    let req = ListRunsRequest {
        event_id: Some(event.to_string()),
        ..ListRunsRequest::default()
    };
    let runs = w.list_all(req).await;
    let shown: Vec<_> = runs
        .iter()
        .map(|r| (r.function.as_str(), r.status, r.event_id))
        .collect();
    // Created in function-name order, so listed newest first: "notify", then "charge".
    let queued = RunStatus::Queued;
    assert_eq!(
        shown,
        [
            ("notify", queued, Some(event)),
            ("charge", queued, Some(event))
        ]
    );
}

#[given(regex = r#"^function "charge" with no trigger$"#)]
async fn charge_untriggered(w: &mut Runs) {
    w.put_named("charge", &[]).await;
}

#[given(regex = r#"^functions "charge" and "refund" with no trigger$"#)]
async fn two_untriggered(w: &mut Runs) {
    w.put_named("charge", &[]).await;
    w.put_named("refund", &[]).await;
}

#[when(regex = r#"^the builder starts "charge" with input (.+)$"#)]
async fn starts_with_input(w: &mut Runs, input: String) {
    let input = match input.as_str() {
        "built: none" => None,
        "built: JSON of 524,288 bytes" => Some(json_of(524_288)),
        "built: JSON of 524,289 bytes" => Some(json_of(524_289)),
        json => Some(json.as_bytes().to_vec()),
    };
    w.start_with("charge", input, None).await;
    if let Some(started) = &w.start {
        w.run_id = Some(started.run_id.to_string());
    }
}

#[then(regex = r#"^a queued run of "charge" exists with input (.+) and no event$"#)]
async fn queued_with_input(w: &mut Runs, input: String) {
    let started = w.start.clone().expect("a run was started");
    assert!(!started.duplicate);
    let run = w.run().await;
    assert_eq!(
        (run.function.as_str(), run.status, run.event_id),
        ("charge", RunStatus::Queued, None)
    );
    // Byte for byte as sent.
    assert_eq!(run.input, Some(input.into_bytes()));
}

#[then("listing events shows none")]
async fn no_events(w: &mut Runs) {
    let builder = w.builder().await;
    let req = ListEventsRequest {
        limit: None,
        cursor: None,
        name: None,
    };
    let page = w.ops().list_events(&builder, req).await.unwrap();
    assert_eq!((page.events.len(), page.next), (0, None));
}

#[then("the run's input is null")]
async fn input_null(w: &mut Runs) {
    assert!(matches!(w.outcome, Some(Ok(()))), "{:?}", w.outcome);
    let run = w.run().await;
    assert_eq!(run.input.as_deref(), Some(b"null".as_slice()));
}

#[then("a run is created")]
async fn run_created(w: &mut Runs) {
    assert!(matches!(w.outcome, Some(Ok(()))), "{:?}", w.outcome);
    let run = w.run().await;
    assert_eq!(run.input, Some(json_of(524_288)));
}

#[given(regex = r#"^the builder started "charge" with key "k-1"$"#)]
async fn started_keyed(w: &mut Runs) {
    w.start_with("charge", None, Some("k-1")).await;
    let started = w.start.clone().expect("a run was started");
    assert!(!started.duplicate);
    w.run_id = Some(started.run_id.to_string());
}

#[when(regex = r#"^the builder starts "charge" with key "k-1" and another input$"#)]
async fn starts_keyed_again(w: &mut Runs) {
    w.start_with("charge", Some(br#"{"other": true}"#.to_vec()), Some("k-1"))
        .await;
}

#[then("the answer is the first run and a duplicate")]
async fn first_and_duplicate(w: &mut Runs) {
    let started = w.start.clone().expect("an answer");
    assert_eq!(
        (Some(started.run_id.to_string()), started.duplicate),
        (w.run_id.clone(), true)
    );
    // The first run keeps the first start's input.
    assert_eq!(w.run().await.input.as_deref(), Some(b"null".as_slice()));
}

#[when(regex = r#"^the builder starts "(refund|charge)" with key "k-1"$"#)]
async fn starts_keyed(w: &mut Runs, function: String) {
    w.start_with(&function, None, Some("k-1")).await;
}

#[then(regex = r#"^"refund" has no run$"#)]
async fn refund_no_run(w: &mut Runs) {
    let req = ListRunsRequest {
        function: Some("refund".into()),
        ..ListRunsRequest::default()
    };
    assert_eq!(w.list_all(req).await, []);
}

#[then("the answer is a new run")]
async fn a_new_run(w: &mut Runs) {
    let started = w.start.clone().expect("a run was started");
    assert!(!started.duplicate);
    w.run_id = Some(started.run_id.to_string());
    let run = w.run().await;
    assert_eq!(
        (run.function.as_str(), run.status, run.event_id),
        ("charge", RunStatus::Queued, None)
    );
    // The event's key named no run: it is the only one.
    let all = w.list_all(ListRunsRequest::default()).await;
    let ids: Vec<_> = all.iter().map(|r| r.run_id).collect();
    assert_eq!(ids, [started.run_id]);
}

#[when(regex = r#"^the builder starts "nobody"$"#)]
async fn starts_nobody(w: &mut Runs) {
    w.start_with("nobody", None, None).await;
}

// ---- Reading runs ----

#[given(
    regex = r#"^runs of "charge" and "refund", some completed, some queued, two created by one event$"#
)]
async fn mixed_runs(w: &mut Runs) {
    w.put_named("charge", &["order.placed"]).await;
    w.put_named("refund", &["order.placed"]).await;
    // Runs 1 ("charge") and 2 ("refund") of one event, then 3 to 6 started, "charge" and "refund"
    // in turn.
    let req = EmitRequest {
        content_type: None,
        name: "order.placed".into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    w.emit(req).await;
    for f in ["charge", "refund", "charge", "refund"] {
        w.start_with(f, None, None).await;
        let started = w.start.clone().expect("a run was started");
        w.started.push(started.run_id.to_string());
    }
    // Each claim takes the first created run of its pair: 1, 2, then 3, each completed.
    let mut first = Vec::new();
    for pair in ["charge@v1", "refund@v1", "charge@v1"] {
        let claim = w.executor_claims(&[pair]).await.expect("a due run");
        let req = CompleteRunRequest {
            lease: claim.lease.to_string(),
            steps: 0,
            output: Some(b"{}".to_vec()),
        };
        w.ops().complete_run(&w.executor(), req).await.unwrap();
        first.push(claim.lease.run.to_string());
    }
    assert_eq!(first[2], w.started[0], "the third claim takes run 3");
    // Runs 1 to 6, in creation order.
    w.started.splice(0..0, first[..2].iter().cloned());
}

#[when("the builder lists runs by function, by status, by event, and by all three")]
async fn lists_runs(w: &mut Runs) {
    let event = w.emitted[0].event_id.to_string();
    let queries = [
        ListRunsRequest {
            function: Some("charge".into()),
            ..ListRunsRequest::default()
        },
        ListRunsRequest {
            status: Some(RunStatus::Completed),
            ..ListRunsRequest::default()
        },
        ListRunsRequest {
            event_id: Some(event.clone()),
            ..ListRunsRequest::default()
        },
        ListRunsRequest {
            function: Some("charge".into()),
            status: Some(RunStatus::Completed),
            event_id: Some(event),
            ..ListRunsRequest::default()
        },
    ];
    for req in queries {
        let runs = w.list_all(req).await;
        w.listed.push(runs);
    }
}

#[then("each page holds exactly the runs that match, newest first, without inputs or outputs")]
async fn pages_match(w: &mut Runs) {
    // Runs 1 to 6: "charge" 1, 3 and 5; 1 and 2 of the event; 1, 2 and 3 completed.
    let run = |n: usize| w.started[n - 1].clone();
    let expected = [
        vec![run(5), run(3), run(1)],
        vec![run(3), run(2), run(1)],
        vec![run(2), run(1)],
        vec![run(1)],
    ];
    let got: Vec<Vec<String>> = w
        .listed
        .iter()
        .map(|runs| runs.iter().map(|r| r.run_id.to_string()).collect())
        .collect();
    assert_eq!(got, expected);
    // A listed run is the run as it reads, less its input, output and error message, which a
    // summary has no field for.
    let bootstrap = call(w.bootstrap.as_ref().unwrap());
    for listed in w.listed.iter().flatten() {
        let req = GetRunRequest {
            run_id: listed.run_id.to_string(),
            ..GetRunRequest::default()
        };
        let r = w.ops().get_run(&bootstrap, req).await.unwrap();
        let summary = RunSummary {
            run_id: r.run_id,
            function: r.function,
            code: r.code,
            status: r.status,
            event_id: r.event_id,
            created_at: r.created_at,
            created_by: r.created_by,
            due_at: r.due_at,
            execution: r.execution,
            lease_until: r.lease_until,
            steps: r.steps,
            step: r.step,
            lost_leases: r.lost_leases,
            error: r.error.map(|e| ironflowx_proto::ListedError {
                code: e.code,
                step: e.step,
            }),
            ended_at: r.ended_at,
            body_failures: r.body_failures,
        };
        assert_eq!(*listed, summary);
    }
}

#[when("the builder gets a run that does not exist")]
async fn gets_unknown_run(w: &mut Runs) {
    let builder = w.builder().await;
    let req = GetRunRequest {
        run_id: "0190b5f0-0000-7000-8000-000000000999".into(),
        ..GetRunRequest::default()
    };
    w.subject = "run";
    w.outcome = Some(w.ops().get_run(&builder, req).await.map(drop));
}

// ---- Restarts and clocks ----

const HOUR: i64 = 3_600_000;

#[given("the clock was set an hour ahead, an event was emitted, and the clock was set back")]
async fn clock_set_back(w: &mut Runs) {
    w.clock.step(HOUR);
    w.emit(EmitRequest {
        content_type: None,
        name: "order.placed".into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    })
    .await;
    w.clock.step(-HOUR);
}

/// The run is due at its start, stamped by the event clock an hour ahead of the clock, and the
/// claim reads that same event clock (RUN-10).
#[when(regex = r#"^the builder starts "charge" and the executor claims without waiting$"#)]
async fn starts_and_claims(w: &mut Runs) {
    w.start().await;
    w.claim = Some(w.claim(&w.executor(), &["charge@v1"]).await);
}

#[then("it gets that run")]
async fn gets_that_run(w: &mut Runs) {
    let claim = w.claim.as_ref().expect("a claim").as_ref().unwrap();
    let claim = claim.as_ref().expect("the run is due");
    assert_eq!(Some(claim.lease.run.to_string()), w.run_id);
    let run = w.run().await;
    let ahead = Timestamp::from_millis(w.clock.now().as_millis() + HOUR);
    assert_eq!(run.created_at, ahead, "stamped by the event clock");
}

#[given(
    regex = r#"^the executor claimed a run with a 10 second lease and began step 1 "email" as once$"#
)]
async fn claimed_and_began_once(w: &mut Runs) {
    w.start().await;
    let claim = w.claim_for(&w.executor(), &["charge@v1"], Some(10)).await;
    let lease = claim.unwrap().expect("a due run").lease.to_string();
    let req = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "email".into(),
        once: true,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let begun = w.ops().begin_step(&w.executor(), req).await.unwrap();
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    w.lease = Some(lease);
}

/// A restart in the test's process: the engine closes, its clock moves on while it is down, and it
/// opens on the same root and keys.
#[when("the engine is closed, 60 seconds pass, and it is opened again")]
async fn closed_and_opened(w: &mut Runs) {
    reopen(w, 60_000).await;
}

async fn reopen(w: &mut Runs, millis: i64) {
    assert!(!w.remote, "a restart is @local");
    w.ops.take().expect("an engine").close().await;
    w.clock.step(millis);
    open_again(w).await;
}

/// Opens the scenario's closed engine on its directory.
async fn open_again(w: &mut Runs) {
    let clock = Told::new(w.clock.clone(), &w.told);
    let opened = Engine::open(w.dir.path(), clock, None).await.unwrap();
    assert!(
        opened.minted.is_none(),
        "an open of an engine mints nothing"
    );
    w.ops = Some(Adapter::Engine(opened.engine));
}

#[then("the first executor completes step 1 and the run, in execution 1")]
#[then("the first run's execution completes step 1 and the run")]
async fn first_completes(w: &mut Runs) {
    let lease = w.lease.clone().expect("the first lease");
    let req = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: Some(b"\"sent\"".to_vec()),
    };
    let completed = w.ops().complete_step(&w.executor(), req).await.unwrap();
    let output = b"\"sent\"".to_vec();
    assert_eq!(completed, CompleteStepResponse::Completed { output });
    let req = CompleteRunRequest {
        lease,
        steps: 1,
        output: None,
    };
    w.ops().complete_run(&w.executor(), req).await.unwrap();
    let run = w.run().await;
    assert_eq!(
        (run.status, run.execution, run.lost_leases),
        (RunStatus::Completed, 1, 0)
    );
}

/// Runs `file` through the door or on the engine, its pending cases apart: whether a case failed,
/// how many passed, and how many pending cases ran without passing. The first call in a process
/// first checks [`aside`] ([`aside_yields`], [`aside_hands_over`]).
pub async fn run<W: World + cucumber::codegen::WorldInventory + Served + Scratch + fmt::Debug>(
    file: &'static str,
    remote: bool,
) -> (bool, usize, usize) {
    if !ASIDE_CHECKED.swap(true, Ordering::Relaxed) {
        aside_yields().await;
        aside_hands_over().await;
    }
    let pass = async |pending: bool| {
        let cucumber = W::cucumber::<&str>()
            .with_parser(super::Unescaped)
            .before(move |_, _, _, world| {
                world.set_remote(remote);
                Box::pin(async {})
            })
            .after(move |_, _, _, _, world| {
                Box::pin(async move {
                    let Some(world) = world else { return };
                    if let Some(ops) = world.take_ops() {
                        assert_eq!(matches!(ops, Adapter::Door(..)), remote, "the adapter");
                        ops.close().await;
                    }
                    // The engine is closed, so its directory can go.
                    remove_aside([world.dir()]).await;
                })
            })
            .max_concurrent_scenarios(if remote { SERVED } else { 64 });
        let filter = move |_: &_, _: Option<&_>, scenario: &cucumber::gherkin::Scenario| {
            selected(scenario, remote) && scenario.tags.iter().any(|t| t == "pending") == pending
        };
        // A pending case is not built: a step it needs may be missing, so it is not failed for
        // that; it must not pass. Each pass: whether it failed, and its passed, skipped and failed
        // cases.
        let counts = |failed: bool, stats: &cucumber::writer::summarize::Stats| {
            (failed, stats.passed, stats.skipped, stats.failed)
        };
        if pending {
            let w = cucumber.filter_run(file, filter).await;
            counts(w.execution_has_failed(), w.scenarios_stats())
        } else {
            let w = cucumber.fail_on_skipped().filter_run(file, filter).await;
            counts(w.execution_has_failed(), w.scenarios_stats())
        }
    };
    let (failed, passed, ..) = pass(false).await;
    let (_, pending_passed, skipped, not_passed) = pass(true).await;
    assert_eq!(
        pending_passed, 0,
        "{file}: a pending case passes: drop its @pending tag"
    );
    (failed, passed, skipped + not_passed)
}

const REPORT_CODE: &str = "test_failure";
const REPORT_MESSAGE: &str = "the executor reported a failure";

fn step_fail(lease: String, position: u32, final_failure: bool) -> FailStepRequest {
    FailStepRequest {
        lease,
        position,
        code: Some(REPORT_CODE.into()),
        message: REPORT_MESSAGE.into(),
        final_failure,
        retry_after_seconds: None,
    }
}

fn body_fail(lease: String, final_failure: bool) -> FailRunRequest {
    FailRunRequest {
        lease,
        code: Some(REPORT_CODE.into()),
        message: Some(REPORT_MESSAGE.into()),
        final_failure: Some(final_failure),
        ..FailRunRequest::default()
    }
}

fn report_error(step: Option<(u32, &str)>) -> RunError {
    RunError {
        code: Some(REPORT_CODE.into()),
        message: REPORT_MESSAGE.into(),
        step: step.map(|(position, name)| StepRef {
            position,
            name: name.into(),
        }),
    }
}

#[when("it completes step 1 with output 2")]
async fn attempts_overwrite(w: &mut Runs) {
    let req = CompleteStepRequest {
        lease: w.lease(),
        position: 1,
        output: Some(b"2".to_vec()),
    };
    w.completed = Some(w.ops().complete_step(&w.executor(), req).await.unwrap());
}

#[when(regex = r"^it fails step (\d+)$")]
async fn it_fails_step(w: &mut Runs, position: u32) {
    w.report_step(step_fail(w.lease(), position, false)).await;
}

#[then("both answers are completed with output 1")]
fn first_outcome_stands(w: &mut Runs) {
    let output = b"1".to_vec();
    assert_eq!(
        w.completed,
        Some(CompleteStepResponse::Completed {
            output: output.clone()
        })
    );
    assert_eq!(w.step_failure, Some(FailStepResponse::Completed { output }));
}

#[when("it fails step 1 with a failure that is not final")]
async fn fails_once_step(w: &mut Runs) {
    w.expected_error = Some(report_error(Some((1, "email"))));
    it_fails_step(w, 1).await;
}

#[then("the engine answers failed with that error")]
fn answered_step_failure(w: &mut Runs) {
    let error = w.expected_error.clone().expect("the reported error");
    assert_eq!(w.step_failure, Some(FailStepResponse::Failed { error }));
}

#[then("the engine answers failed with that error, and the execution goes on")]
async fn continues_after_failure(w: &mut Runs) {
    answered_step_failure(w);
    let run = w.run().await;
    let lease: Lease = w.lease().parse().unwrap();
    assert_eq!(
        (run.status, run.execution, run.step, run.error),
        (
            RunStatus::Running,
            lease.execution,
            None,
            w.expected_error.clone()
        )
    );
}

#[given(regex = r#"^an execution completed step 1 "reserve" and failed step 2 "pay"$"#)]
async fn failed_second(w: &mut Runs) {
    completed_one(w).await;
    assert_eq!(
        w.begin(&w.executor(), &w.lease(), 2, "pay").await,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    w.report_step(step_fail(w.lease(), 2, false)).await;
}

#[then("the engine answered retry with a due time about 1 second later")]
fn retry_in_a_second(w: &mut Runs) {
    let millis = w.retry_due().as_millis() - w.failed_at.unwrap().as_millis();
    assert!((900..=1100).contains(&millis), "{millis}");
}

#[then("the run reads as queued with that due time and the failure as its error")]
async fn queued_for_step_retry(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (
            run.status,
            run.due_at,
            run.error,
            run.lease_until,
            run.step.as_deref()
        ),
        (
            RunStatus::Queued,
            Some(w.retry_due()),
            Some(report_error(Some((2, "pay")))),
            None,
            Some("pay")
        )
    );
}

#[when(regex = r#"^the run is due and another execution replays step 1 and begins step 2 "pay"$"#)]
async fn replay_and_retry_step(w: &mut Runs) {
    w.retry_claimed().await;
    for (position, name) in [(1, "reserve"), (2, "pay")] {
        w.replayed
            .push(w.begin(&w.executor(), &w.lease(), position, name).await);
    }
}

#[then("step 1 is answered completed, and step 2 is answered run, attempt 2")]
fn replay_then_attempt_two(w: &mut Runs) {
    assert_eq!(
        w.replayed,
        [
            BeginStepResponse::Completed {
                output: b"1".to_vec()
            },
            BeginStepResponse::Run {
                attempt: 2,
                timeout_at: None
            }
        ]
    );
}

#[given("the execution failed the run outside any step")]
async fn body_failed(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    fail_body(w).await;
}

#[then("the engine answered retry")]
#[then("the engine answers retry")]
#[then("the engine answered retry for step 2")]
fn answered_retry(w: &mut Runs) {
    w.retry_due();
}

#[when("the run is due and another execution completes it")]
async fn completes_retried_run(w: &mut Runs) {
    let claim = w.retry_claimed().await;
    let end = w.end(0, None).await;
    assert_eq!(
        (end.run_id, end.status, end.error),
        (
            claim.lease.run,
            RunStatus::Completed,
            Some(report_error(None))
        )
    );
}

#[then("the run reads as completed with 1 body failure")]
async fn completed_after_body_failure(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.body_failures, run.execution),
        (RunStatus::Completed, 1, 2)
    );
}

#[given(
    regex = r#"^function "charge" with first delay (\d+) seconds and longest delay (\d+) seconds$"#
)]
async fn delay_policy(w: &mut Runs, first: u32, longest: u32) {
    w.put_def(PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        first_delay_seconds: Some(first),
        max_delay_seconds: Some(longest),
        ..PutFunctionRequest::default()
    })
    .await
    .unwrap();
}

#[when("step 1 fails 4 times, each once its run is due")]
async fn fails_four_times(w: &mut Runs) {
    began(w, "pay".into(), String::new(), String::new()).await;
    for attempt in 1..=4 {
        if attempt > 1 {
            w.retry_claimed().await;
            assert_eq!(
                w.begin(&w.executor(), &w.lease(), 1, "pay").await,
                BeginStepResponse::Run {
                    attempt,
                    timeout_at: None
                }
            );
        }
        w.report_step(step_fail(w.lease(), 1, false)).await;
        w.delays
            .push(w.retry_due().as_millis() - w.failed_at.unwrap().as_millis());
    }
}

#[then("the delays were 2, 4, 8 and 10 seconds, each within 10 percent")]
fn delays_double_to_cap(w: &mut Runs) {
    assert_eq!(w.delays.len(), 4);
    for (actual, expected) in w.delays.iter().zip([2000, 4000, 8000, 10000]) {
        assert!(
            (expected * 9 / 10..=expected * 11 / 10).contains(actual),
            "{actual}, expected {expected}"
        );
    }
}

#[then("the run cannot be claimed one second before its due time less that tenth")]
async fn not_before_due(w: &mut Runs) {
    w.run().await;
    let due = w.retry_due().as_millis();
    w.clock.step(due - w.clock.now().as_millis() - 2_000);
    assert_eq!(w.claim(&w.executor(), &["charge@v1"]).await.unwrap(), None);
}

#[given(regex = r#"^step 1 "pay" failed once and its run came due$"#)]
async fn failed_once(w: &mut Runs) {
    began(w, "pay".into(), String::new(), String::new()).await;
    it_fails_step(w, 1).await;
    w.retry_claimed().await;
}

#[when("the next execution fails step 1 again")]
async fn fails_again(w: &mut Runs) {
    assert_eq!(
        w.begin(&w.executor(), &w.lease(), 1, "pay").await,
        BeginStepResponse::Run {
            attempt: 2,
            timeout_at: None
        }
    );
    w.expected_error = Some(report_error(Some((1, "pay"))));
    it_fails_step(w, 1).await;
}

#[then(regex = r#"^completing step 2 "notify" and the run succeeds$"#)]
async fn completes_next_step(w: &mut Runs) {
    w.completes(2, "notify", b"2").await;
    let end = w.end(2, None).await;
    assert_eq!(
        (end.status, end.error),
        (RunStatus::Completed, w.expected_error.clone())
    );
}

#[then("the run reads as completed")]
async fn is_completed(w: &mut Runs) {
    assert_eq!(w.run().await.status, RunStatus::Completed);
}

#[when(regex = r#"^the execution fails step 1 "pay" with a final failure$"#)]
async fn final_step_failure(w: &mut Runs) {
    began(w, "pay".into(), String::new(), String::new()).await;
    w.expected_error = Some(report_error(Some((1, "pay"))));
    w.report_step(step_fail(w.lease(), 1, true)).await;
}

#[when("it fails the run with a final failure")]
async fn final_body_failure(w: &mut Runs) {
    w.expected_error = Some(report_error(None));
    w.report_run(body_fail(w.lease(), true)).await;
}

#[then("the run reads as failed with execution 1")]
async fn failed_first_execution(w: &mut Runs) {
    answers_ended(w).await;
    let run = w.run().await;
    assert_eq!(
        (run.status, run.execution, run.body_failures, run.error),
        (RunStatus::Failed, 1, 1, Some(report_error(None)))
    );
}

#[given("the run failed outside any step once and came due")]
async fn retried_body(w: &mut Runs) {
    body_failed(w).await;
    w.retry_claimed().await;
}

#[when("the next execution fails the run outside any step")]
async fn fail_body(w: &mut Runs) {
    w.report_run(body_fail(w.lease(), false)).await;
}

#[then("the run reads as failed with that error")]
async fn failed_body(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.body_failures, run.error),
        (RunStatus::Failed, 2, Some(report_error(None)))
    );
}

#[when(regex = r#"^the execution fails step 1 "pay", asking to retry after (\d+) seconds$"#)]
async fn asks_later(w: &mut Runs, seconds: u32) {
    began(w, "pay".into(), String::new(), String::new()).await;
    let mut req = step_fail(w.lease(), 1, false);
    req.retry_after_seconds = Some(seconds);
    w.report_step(req).await;
}

#[then(regex = r"^the engine answers retry with a due time (\d+) seconds later$")]
fn retry_at(w: &mut Runs, seconds: i64) {
    assert_eq!(
        w.retry_due().as_millis(),
        w.failed_at.unwrap().as_millis() + seconds * 1000
    );
}

#[given(regex = r#"^function "charge" with (\d+) attempt, and a run of it was claimed$"#)]
async fn limited_and_claimed(w: &mut Runs, attempts: u32) {
    charge_attempts(w, attempts).await;
    w.start().await;
    w.claim_it().await;
}

#[given(regex = r#"^the builder put "charge" with code "v1" and (\d+) attempts$"#)]
async fn replaced_policy(w: &mut Runs, attempts: u32) {
    charge_attempts(w, attempts).await;
}

#[when(regex = r#"^the execution fails step 1 "pay"$"#)]
async fn open_and_fail_step(w: &mut Runs) {
    assert_eq!(
        w.begin(&w.executor(), &w.lease(), 1, "pay").await,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    it_fails_step(w, 1).await;
}

#[when(regex = r#"^step 1 "a" fails once and then completes, and step 2 "b" fails once$"#)]
async fn each_step_fails_once(w: &mut Runs) {
    began(w, "a".into(), String::new(), String::new()).await;
    it_fails_step(w, 1).await;
    w.retry_claimed().await;
    assert_eq!(
        w.begin(&w.executor(), &w.lease(), 1, "a").await,
        BeginStepResponse::Run {
            attempt: 2,
            timeout_at: None
        }
    );
    let req = CompleteStepRequest {
        lease: w.lease(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    assert_eq!(
        w.ops().complete_step(&w.executor(), req).await.unwrap(),
        CompleteStepResponse::Completed {
            output: b"1".to_vec()
        }
    );
    assert_eq!(
        w.begin(&w.executor(), &w.lease(), 2, "b").await,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    it_fails_step(w, 2).await;
}

enum RepeatedCall {
    Begin(BeginStepRequest),
    CompleteStep(CompleteStepRequest),
    FailStep(FailStepRequest),
    CompleteRun(CompleteRunRequest),
    FailRun(FailRunRequest),
    Release(ReleaseRunRequest),
}

#[derive(Debug, PartialEq, Eq)]
enum LeaseAnswer {
    Begun(BeginStepResponse),
    Completed(CompleteStepResponse),
    StepFailed(FailStepResponse),
    Ended(RunEnd),
    RunFailed(FailRunResponse),
    Released(Timestamp),
}

impl RepeatedCall {
    async fn send(&self, w: &Runs) -> LeaseAnswer {
        let (ops, cx) = (w.ops(), w.executor());
        match self {
            Self::Begin(req) => LeaseAnswer::Begun(ops.begin_step(&cx, req.clone()).await.unwrap()),
            Self::CompleteStep(req) => {
                LeaseAnswer::Completed(ops.complete_step(&cx, req.clone()).await.unwrap())
            }
            Self::FailStep(req) => {
                LeaseAnswer::StepFailed(ops.fail_step(&cx, req.clone()).await.unwrap())
            }
            Self::CompleteRun(req) => {
                LeaseAnswer::Ended(ops.complete_run(&cx, req.clone()).await.unwrap())
            }
            Self::FailRun(req) => {
                LeaseAnswer::RunFailed(ops.fail_run(&cx, req.clone()).await.unwrap())
            }
            Self::Release(req) => {
                LeaseAnswer::Released(ops.release_run(&cx, req.clone()).await.unwrap())
            }
        }
    }
}

#[given(regex = r"^an execution that (.+)$")]
async fn execution_that(w: &mut Runs, did: String) {
    w.start().await;
    w.claim_it().await;
    let lease = w.lease();
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        once: did.ends_with("as once"),
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    if did.contains("step 1") && !did.starts_with("began") {
        assert_eq!(
            w.ops()
                .begin_step(&w.executor(), begin.clone())
                .await
                .unwrap(),
            BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            }
        );
    }
    let req = match did.as_str() {
        r#"began step 1 "pay""# | r#"began step 1 "pay" as once"# => RepeatedCall::Begin(begin),
        r#"completed step 1 "pay""# => RepeatedCall::CompleteStep(CompleteStepRequest {
            lease,
            position: 1,
            output: Some(b"1".to_vec()),
        }),
        r#"failed step 1 "pay" to be retried"# | r#"failed step 1 "pay" with a final failure"# => {
            RepeatedCall::FailStep(step_fail(lease, 1, did.ends_with("final failure")))
        }
        "completed the run" => RepeatedCall::CompleteRun(CompleteRunRequest {
            lease,
            steps: 0,
            output: None,
        }),
        "failed the run to be retried" | "failed the run with a final failure" => {
            RepeatedCall::FailRun(body_fail(lease, did.ends_with("final failure")))
        }
        "released the run" => RepeatedCall::Release(ReleaseRunRequest { lease }),
        _ => panic!("no such call: {did}"),
    };
    let first = req.send(w).await;
    match (&first, did.as_str()) {
        (
            LeaseAnswer::Begun(BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None,
            }),
            did,
        ) if did.starts_with("began") => {}
        (
            LeaseAnswer::Completed(CompleteStepResponse::Completed { output }),
            r#"completed step 1 "pay""#,
        ) => assert_eq!(output, b"1"),
        (
            LeaseAnswer::StepFailed(FailStepResponse::Retry { .. }),
            r#"failed step 1 "pay" to be retried"#,
        ) => {}
        (
            LeaseAnswer::StepFailed(FailStepResponse::Failed { error }),
            r#"failed step 1 "pay" with a final failure"#,
        ) => assert_eq!(error, &report_error(Some((1, "pay")))),
        (LeaseAnswer::Ended(end), "completed the run") => {
            assert_eq!(
                *end,
                RunEnd {
                    run_id: w.run_id.as_ref().unwrap().parse().unwrap(),
                    status: RunStatus::Completed,
                    error: None
                }
            );
        }
        (LeaseAnswer::RunFailed(FailRunResponse::Retry { .. }), "failed the run to be retried") => {
        }
        (
            LeaseAnswer::RunFailed(FailRunResponse::Ended(end)),
            "failed the run with a final failure",
        ) => assert_eq!(
            *end,
            RunEnd {
                run_id: w.run_id.as_ref().unwrap().parse().unwrap(),
                status: RunStatus::Failed,
                error: Some(report_error(None)),
            }
        ),
        (LeaseAnswer::Released(at), "released the run") => assert_eq!(*at, w.clock.now()),
        _ => panic!("{did}: {first:?}"),
    }
    w.repeated_call = Some(req);
    w.repeated_answer = Some(first);
}

#[when("it sends the same call again")]
async fn repeats_call(w: &mut Runs) {
    let run = w.run().await;
    let before = w.log().await;
    w.clock.step(1);
    let second = w.repeated_call.as_ref().unwrap().send(w).await;
    assert_eq!(w.run().await, run);
    assert!(w.log().await == before, "the repeat appended a record");
    w.repeated_again = Some(second);
}

#[then("it gets the same answer, and nothing new is recorded")]
fn no_new_record(w: &mut Runs) {
    assert_eq!(
        w.repeated_answer.as_ref().unwrap(),
        w.repeated_again.as_ref().unwrap()
    );
}

#[when(
    regex = r#"^the executor claims a run of "charge" and (completes|fails, with a final failure) it$"#
)]
async fn end_for_event(w: &mut Runs, ends: String) {
    w.start().await;
    w.claim_it().await;
    if ends == "completes" {
        assert_eq!(w.end(0, None).await.status, RunStatus::Completed);
    } else {
        final_body_failure(w).await;
        answers_ended(w).await;
    }
}

#[then(
    regex = r#"^listing events shows one "([^"]+)" that names the run, "charge" and "v1", emitted by the executor's key$"#
)]
async fn listed_end(w: &mut Runs, name: String) {
    let event = w.only_event().await;
    let executor = w
        .ops()
        .whoami(&w.executor(), WhoamiRequest {})
        .await
        .unwrap()
        .key_id
        .unwrap();
    assert_eq!(
        (
            event.name.as_str(),
            event.version,
            event.emitted_by.to_string()
        ),
        (name.as_str(), 1, format!("key:{executor}"))
    );
    let data: serde_json::Value = serde_json::from_slice(&event.data).unwrap();
    assert_eq!(data["run_id"], w.run_id.as_deref().unwrap());
    assert_eq!(data["function"], "charge");
    assert_eq!(data["code"], "v1");
    w.end_event = Some(event);
}

#[then(regex = r"^its data holds (no error and no output|the error)$")]
fn end_event_data(w: &mut Runs, error: String) {
    let data: serde_json::Value =
        serde_json::from_slice(&w.end_event.as_ref().unwrap().data).unwrap();
    let mut expected = serde_json::json!({"run_id": w.run_id, "function": "charge", "code": "v1"});
    if error == "the error" {
        let error = w.expected_error.as_ref().unwrap();
        expected["error"] = serde_json::json!({"code": error.code, "message": error.message});
    }
    assert_eq!(data, expected);
}

#[given("the execution completed its run with output 1")]
async fn already_completed(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    assert_eq!(
        w.end(0, Some(b"1".to_vec())).await.status,
        RunStatus::Completed
    );
    w.before = Some(w.run().await);
    w.end_event = Some(w.only_event().await);
    w.clock.step(1);
}

#[when("it completes the run with output 2")]
async fn completes_again(w: &mut Runs) {
    w.ended = Some(w.end(0, Some(b"2".to_vec())).await);
}

#[when("it fails the run")]
async fn fails_ended_run(w: &mut Runs) {
    fail_body(w).await;
}

#[then("the engine answers ended, completed")]
fn answered_completed_end(w: &mut Runs) {
    let end = match (&w.begun, &w.ended) {
        (Some(BeginStepResponse::Ended(end)), _) | (_, Some(end)) => end,
        other => panic!("expected ended, got {other:?}"),
    };
    assert_eq!(
        (end.run_id.to_string(), end.status, &end.error),
        (w.run_id.clone().unwrap(), RunStatus::Completed, &None)
    );
}

#[then("the run reads as completed with output 1, and has one end event")]
async fn completed_once(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(Some(&run), w.before.as_ref());
    assert_eq!(
        (run.status, run.output, run.body_failures),
        (RunStatus::Completed, Some(b"1".to_vec()), 0)
    );
    let event = w.only_event().await;
    assert_eq!(event.name, "ironflowx.run.completed");
    assert_eq!(Some(&event), w.end_event.as_ref());
}

#[when(regex = r#"^the execution fails step 1 "pay" with code "([^"]+)"$"#)]
async fn reports_owned_code(w: &mut Runs, code: String) {
    began(w, "pay".into(), String::new(), String::new()).await;
    let mut req = step_fail(w.lease(), 1, false);
    req.code = Some(code);
    w.report_step(req).await;
}

#[then("step 1 is still open")]
async fn still_open(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.steps, run.step.as_deref(), run.error),
        (RunStatus::Running, 1, Some("pay"), None)
    );
}

#[when(regex = r"^the execution completes (a step|the run) with (.+)$")]
async fn completes_bad_output(w: &mut Runs, what: String, output: String) {
    w.start().await;
    w.claim_it().await;
    let output = match output.as_str() {
        "built: JSON of 524,289 bytes" => format!("\"{}\"", "a".repeat(524_287)).into_bytes(),
        "built: text that is not JSON" => b"not JSON".to_vec(),
        other => other.as_bytes().to_vec(),
    };
    let cx = w.executor();
    let lease = w.lease();
    w.outcome = Some(if what == "a step" {
        assert_eq!(
            w.begin(&cx, &lease, 1, "pay").await,
            BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            }
        );
        let req = CompleteStepRequest {
            lease,
            position: 1,
            output: Some(output),
        };
        w.ops().complete_step(&cx, req).await.map(drop)
    } else {
        let req = CompleteRunRequest {
            lease,
            steps: 0,
            output: Some(output),
        };
        w.ops().complete_run(&cx, req).await.map(drop)
    });
}

#[given(regex = r#"^step 1 "email" failed with (.+)$"#)]
async fn failed_email(w: &mut Runs, why: String) {
    if why == "a final failure of the executor's own" {
        began(w, "email".into(), String::new(), String::new()).await;
        w.expected_error = Some(report_error(Some((1, "email"))));
        w.report_step(step_fail(w.lease(), 1, true)).await;
        answered_step_failure(w);
    } else {
        assert_eq!(why, r#""ironflowx.unknown_outcome" of a once step"#);
        began(
            w,
            "email".into(),
            " as once".into(),
            " and released its run".into(),
        )
        .await;
        let lease = w.another_execution(2).await;
        let another = w.another().await;
        w.begun = Some(w.begin(&another, &lease, 1, "email").await);
        answers_unknown_outcome(w);
        let Some(BeginStepResponse::Failed { error }) = w.begun.take() else {
            unreachable!()
        };
        w.expected_error = Some(error);
        w.executor = w.another.take();
    }
}

#[when("the execution fails the run, naming step 1 as the failed step")]
async fn fails_with_email_error(w: &mut Runs) {
    w.report_run(FailRunRequest {
        lease: w.lease(),
        failed_step: Some(1),
        ..FailRunRequest::default()
    })
    .await;
}

#[then(
    regex = r#"^the run reads as failed with that error and step 1 "email", and no body failure$"#
)]
async fn failed_with_email(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.error, run.body_failures),
        (RunStatus::Failed, w.expected_error.clone(), 0)
    );
}

#[then("its end event holds that error")]
async fn end_event_holds_error(w: &mut Runs) {
    listed_end(w, "ironflowx.run.failed".into()).await;
    end_event_data(w, "the error".into());
}

#[when(regex = r"^it fails the run, naming step (\d+) (as the failed step|and a message)$")]
async fn names_failed_step(w: &mut Runs, position: u32, with: String) {
    let req = FailRunRequest {
        lease: w.lease(),
        failed_step: Some(position),
        message: (with == "and a message").then(|| REPORT_MESSAGE.into()),
        ..FailRunRequest::default()
    };
    w.report_run(req).await;
}

#[given(
    regex = r#"^a run with a lease of 60 seconds and step 1 "pay" open, and a run due in 5 seconds$"#
)]
async fn running_and_due_later(w: &mut Runs) {
    began(w, "pay".into(), String::new(), String::new()).await;
    let first = (w.run_id.clone(), w.lease());
    w.start().await;
    w.claim_it().await;
    let mut req = body_fail(w.lease(), false);
    req.retry_after_seconds = Some(5);
    w.report_run(req).await;
    retry_at(w, 5);
    w.run().await;
    w.other_run = w.run_id.take();
    (w.run_id, w.lease) = (first.0, Some(first.1));
}

#[when("the engine is closed and opened again")]
async fn reopened_without_time_passing(w: &mut Runs) {
    reopen(w, 0).await;
}

#[then("once 5 seconds have passed the second run is claimed")]
async fn second_run_is_due(w: &mut Runs) {
    assert_eq!(w.claim(&w.executor(), &["charge@v1"]).await.unwrap(), None);
    w.clock.step(4_999);
    assert_eq!(w.claim(&w.executor(), &["charge@v1"]).await.unwrap(), None);
    w.clock.step(1);
    let claim = w
        .claim(&w.executor(), &["charge@v1"])
        .await
        .unwrap()
        .expect("the retry is due");
    assert_eq!(
        (Some(claim.lease.run.to_string()), claim.lease.execution),
        (w.other_run.clone(), 2)
    );
}

// ---- Engine events by name ----

#[given(regex = r#"^two runs of "charge", the first completed and the second failed$"#)]
async fn completed_then_failed(w: &mut Runs) {
    end_for_event(w, "completes".into()).await;
    end_for_event(w, "fails, with a final failure".into()).await;
}

#[when(regex = r#"^the builder lists events with name "([^"]+)"$"#)]
async fn builder_lists_by_name(w: &mut Runs, name: String) {
    let builder = w.builder().await;
    let req = ListEventsRequest {
        name: Some(name),
        ..ListEventsRequest::default()
    };
    w.events = Some(w.ops().list_events(&builder, req).await.unwrap());
}

#[then("the page holds one event, naming the second run")]
fn one_naming_second(w: &mut Runs) {
    let page = w.events.as_ref().expect("a list of events");
    assert_eq!((page.events.len(), &page.next), (1, &None));
    let event = &page.events[0];
    let data: serde_json::Value = serde_json::from_slice(&event.data).unwrap();
    assert_eq!(
        (event.name.as_str(), &data["run_id"]),
        ("ironflowx.run.failed", &serde_json::json!(w.started[1]))
    );
}
