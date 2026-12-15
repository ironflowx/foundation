//! Runs `embed::executor`'s loop in process, on an engine with a manual clock, and makes each case
//! it handles happen: a waiting claim, every `BeginStep` answer, renewals during a long step and
//! one left unanswered, a retried step, a refused report, `Conflict` from a later claim, a relabel
//! and a step timeout, the fence check before forwarding a piece, a sleep answered with `run`, and
//! a drain. Each case asserts what the body was answered, the run's journal and how the run
//! stands, and panics when one differs (#385). `tests/executor.rs` runs each as a test, for
//! `ci/stable.sh`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use embed::executor::{Executor, Failure, Over, SLEEP_UNSUPPORTED, Stop};
use ironflowx::cell::{ManualClock, new_env_ref};
use ironflowx::core::limits::{MAX_DATA_BYTES, MAX_ERROR_MESSAGE_BYTES};
use ironflowx::core::{Clock, ErrorKind, Timestamp};
use ironflowx::operations::{Engine, FireError, FireLimit};
use ironflowx::proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, ExplainRunRequest, Explanation, GetRunJournalRequest, GetRunRequest,
    JournalKind, OpError, Operations, PutFunctionRequest, RelabelRunRequest, Run, RunEnd, RunError,
    RunStatus, StartRunRequest,
};

/// 2026-01-01T00:00:00Z: where every scenario's clock starts.
const START: i64 = 1_767_225_600_000;

/// How long a scenario waits for the loop to reach a state before it fails.
const PATIENCE: Duration = Duration::from_secs(30);

/// One scenario's engine, on its own directory and manual clock.
struct Rig {
    dir: PathBuf,
    engine: Arc<Engine>,
    app: Call,
    /// Another caller, `embedder:scenario`: a rival executor, or a step's work acting beside it.
    scenario: Arc<Call>,
    clock: ManualClock,
}

impl Rig {
    async fn open() -> Self {
        let dir = std::env::temp_dir().join(format!("ironflowx-executor-{}", new_env_ref()));
        std::fs::create_dir(&dir).expect("the scenario's directory is created");
        Self::open_at(dir, ManualClock::new(Timestamp::from_millis(START))).await
    }

    /// Closes the engine, once nothing else holds it, and opens it again on its directory and
    /// clock.
    async fn reopen(self) -> Self {
        let engine = Arc::into_inner(self.engine).expect("nothing else holds the engine");
        engine.close().await;
        Self::open_at(self.dir, self.clock).await
    }

    async fn open_at(dir: PathBuf, clock: ManualClock) -> Self {
        let opened = Engine::open(&dir.join("engine"), clock.clone(), None)
            .await
            .expect("the engine opens");
        let engine = Arc::new(opened.engine);
        let app = engine.embedder_call("embed").expect("a valid name");
        let scenario = engine.embedder_call("scenario").expect("a valid name");
        Self {
            dir,
            engine,
            app,
            scenario: Arc::new(scenario),
            clock,
        }
    }

    async fn put(&self, function: PutFunctionRequest) {
        self.engine
            .put_function(&self.app, function)
            .await
            .expect("the function is put");
    }

    async fn start(&self, function: &str) -> String {
        let request = StartRunRequest {
            function: function.to_owned(),
            ..StartRunRequest::default()
        };
        let started = self.engine.start_run(&self.app, request).await;
        started.expect("the run starts").run_id.to_string()
    }

    async fn run(&self, run_id: &str) -> Run {
        let request = GetRunRequest {
            run_id: run_id.to_owned(),
            ..GetRunRequest::default()
        };
        self.engine
            .get_run(&self.app, request)
            .await
            .expect("the run reads")
    }

    async fn explain(&self, run_id: &str) -> Explanation {
        let request = ExplainRunRequest {
            run_id: run_id.to_owned(),
        };
        let explained = self.engine.explain_run(&self.app, request).await;
        explained.expect("the run is explained")
    }

    /// How the run stands: its status, and its output, or its error's code or else message.
    async fn outcome(&self, run_id: &str) -> (RunStatus, Option<String>) {
        let run = self.run(run_id).await;
        let ended = match (run.output, run.error) {
            (Some(output), _) => Some(text(&output).to_owned()),
            (None, Some(e)) => Some(error(e.code.as_ref(), &e.message)),
            (None, None) => None,
        };
        (run.status, ended)
    }

    /// Waits until the run is explained by `reason`.
    async fn until(&self, run_id: &str, reason: &str) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            if self.explain(run_id).await.reason == reason {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "run {run_id} is not {reason} after {PATIENCE:?}: {:?}",
                self.explain(run_id).await
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The run's journal, an entry a line.
    async fn journal(&self, run_id: &str) -> Vec<String> {
        let request = GetRunJournalRequest {
            run_id: run_id.to_owned(),
            limit: 200.try_into().ok(),
            ..GetRunJournalRequest::default()
        };
        let journal = self.engine.get_run_journal(&self.app, request).await;
        let journal = journal.expect("the journal reads");
        assert!(journal.next.is_none(), "one page holds the journal");
        journal
            .entries
            .iter()
            .map(|entry| line(&entry.kind))
            .collect()
    }

    /// The engine, watched: see [`watched::Watched`].
    fn watched(&self) -> watched::Watched {
        watched::Watched::new(Arc::clone(&self.engine))
    }

    /// Serves `executor` on a task of its own.
    fn serve<O: Operations + 'static>(
        &self,
        executor: Executor<O>,
    ) -> tokio::task::JoinHandle<OpError> {
        tokio::spawn(async move { executor.serve().await })
    }

    /// What a step's work may use, as the caller `embedder:scenario`.
    fn hands(&self) -> Hands {
        Hands {
            engine: Arc::clone(&self.engine),
            call: Arc::clone(&self.scenario),
            clock: self.clock.clone(),
        }
    }

    /// Drains the engine, checks the loop ended on the drain's refusal, and closes the engine.
    async fn close(self, served: tokio::task::JoinHandle<OpError>) {
        self.engine.begin_drain();
        drained(served).await;
        self.shut().await;
    }

    /// Closes the engine, once nothing else holds it, and removes its directory.
    async fn shut(self) {
        let engine = Arc::into_inner(self.engine).expect("nothing else holds the engine");
        engine.close().await;
        std::fs::remove_dir_all(&self.dir).expect("the scenario's directory is removed");
    }
}

/// What the loop ended on, once it ends.
async fn ended(served: tokio::task::JoinHandle<OpError>) -> OpError {
    let ended = tokio::time::timeout(PATIENCE, served).await;
    ended
        .expect("the loop did not stop")
        .expect("the loop does not panic")
}

/// Checks the loop ended on a drain's refusal.
async fn drained(served: tokio::task::JoinHandle<OpError>) {
    assert_eq!(
        ended(served).await,
        OpError {
            kind: ErrorKind::Unavailable,
            message: "the engine is stopping".to_owned(),
            hint: Some("claim again once the engine is back".to_owned()),
            reason: Some("engine_stopping".to_owned()),
        }
    );
}

/// A function with no trigger, on code label `v1`.
fn function(name: &str) -> PutFunctionRequest {
    PutFunctionRequest {
        name: name.to_owned(),
        code: "v1".to_owned(),
        ..PutFunctionRequest::default()
    }
}

/// An executor for the scenario's engine, whose claims wait at most a second, so a due time the
/// manual clock reaches is seen within one.
fn executor(rig: &Rig) -> Executor<Engine> {
    executor_on(Arc::clone(&rig.engine), rig)
}

/// An executor as [`executor`]'s, calling `ops` in place of the engine.
fn executor_on<O: Operations + 'static>(ops: Arc<O>, rig: &Rig) -> Executor<O> {
    let call = rig.engine.embedder_call("embed").expect("a valid name");
    let clock = rig.clock.clone();
    Executor::new(ops, call)
        .wait_seconds(1)
        .clock(move || clock.now())
}

fn text(json: &[u8]) -> &str {
    std::str::from_utf8(json).expect("JSON text")
}

fn error(code: Option<&String>, message: &str) -> String {
    code.cloned().unwrap_or_else(|| message.to_owned())
}

/// A journal entry as one line: what happened, by which execution, at which step.
fn line(kind: &JournalKind) -> String {
    match kind {
        JournalKind::Created { .. } => "created".to_owned(),
        JournalKind::Claimed {
            execution,
            lost_leases,
            ..
        } => match lost_leases {
            Some(lost) => format!("claimed {execution}, {lost} lost"),
            None => format!("claimed {execution}"),
        },
        JournalKind::Released { execution, .. } => format!("released {execution}"),
        JournalKind::Relabelled {
            from,
            to,
            execution,
        } => format!("relabelled {from} to {to}, ending {execution:?}"),
        JournalKind::StepBegan {
            execution,
            position,
            name,
            sleep_until,
            deadline,
            ..
        } => {
            let what = match (sleep_until, deadline) {
                (Some(_), _) => " to sleep",
                (None, Some(_)) => " with a deadline",
                (None, None) => "",
            };
            format!("{execution} began {position} {name}{what}")
        }
        JournalKind::StepCompleted {
            execution,
            position,
            output,
        } => format!("{execution} completed {position}: {}", text(output)),
        JournalKind::StepFailed {
            execution,
            position,
            error: e,
            attempt,
            due_at,
        } => {
            let then = if due_at.is_some() { "retried" } else { "final" };
            let error = error(e.code.as_ref(), &e.message);
            format!("{execution} failed {position}, attempt {attempt}, {then}: {error}")
        }
        JournalKind::BodyFailed {
            execution,
            error: e,
            attempt,
            ..
        } => format!(
            "{execution} failed the body, attempt {attempt}: {}",
            error(e.code.as_ref(), &e.message)
        ),
        JournalKind::Completed { execution, output } => {
            format!("{execution} completed the run: {}", text(output))
        }
        JournalKind::Failed {
            execution,
            error: e,
            ..
        } => format!(
            "{execution} failed the run: {}",
            error(e.code.as_ref(), &e.message)
        ),
        other => format!("{other:?}"),
    }
}

/// An engine the scenario watches between the loop and the engine.
mod watched {
    use std::any::Any;
    use std::future::Future;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use ironflowx::cell::ManualClock;
    use ironflowx::core::{ErrorKind, Timestamp};
    use ironflowx::operations::Engine;
    use std::time::Duration;

    use ironflowx::proto::*;
    use tokio::time::Instant;

    use super::{Log, START, millis};

    /// Passes every call on to the engine, and notes each claim sent, with its wait, each claim
    /// answered and each heartbeat.
    pub(super) struct Watched {
        pub(super) engine: Arc<Engine>,
        pub(super) seen: Log<String>,
        /// The heartbeats, counted from 1, that the engine answers and whose answers never
        /// reach the loop.
        pub(super) held: Vec<usize>,
        /// The operations, by method name, refused `ResourceExhausted` without being passed on,
        /// as the proto client refuses a payload over the message limit.
        pub(super) refused: Vec<&'static str>,
        /// How long each heartbeat takes to reach the engine.
        pub(super) heartbeat_delay: Option<std::time::Duration>,
        /// Calls, by method name, each failed once, the first time the method is called: with
        /// `Unavailable`, not passed on; with `Unknown`, passed on and its answer lost.
        pub(super) faults: Mutex<Vec<(&'static str, ErrorKind)>>,
        /// Operations, by method name, every call of which is passed on and none answered: the
        /// first's answer never comes, and each later one's is lost (`Unknown`), its message
        /// naming the call, counted from 1.
        pub(super) unanswered: Vec<&'static str>,
        /// Of [`Self::unanswered`]'s operations, those no call of which is answered at all.
        pub(super) hung: Vec<&'static str>,
        /// The heartbeats, counted from 1, never passed on, nor answered.
        pub(super) stalled: Vec<usize>,
        /// A heartbeat, counted from 1, passed on at the first time after [`Self::follow`]'s
        /// origin and answered at the second.
        pub(super) late: Option<(usize, Duration, Duration)>,
        /// Each lease call as it arrives, with its request, faults or not.
        pub(super) requests: Log<String>,
        /// An operation, by method name, and a call of it, counted from 1, that takes until
        /// nine seconds and a tenth after the first was made to make: the loop stalls between
        /// deciding to send it and sending it. The operation's arrivals are noted in
        /// [`Self::arrivals`], and its first making in [`Self::made_first`].
        pub(super) slow_to_make: Option<(&'static str, usize)>,
        pub(super) made_first: Mutex<Option<std::time::Instant>>,
        pub(super) arrivals: Log<std::time::Instant>,
        /// Each call made, by method name, sent or not.
        pub(super) made: Log<String>,
        /// On a scenario's tokio clock ([`super::Driven`]): before each call the engine's clock is
        /// set to [`START`] plus the time since this instant, and steps, heartbeats and reports
        /// are noted with that time, and a run's completion when it is answered.
        pub(super) follow: Option<(ManualClock, Instant)>,
        heartbeats: AtomicUsize,
        /// Calls at the engine.
        out: AtomicUsize,
    }

    impl Watched {
        pub(super) fn new(engine: Arc<Engine>) -> Self {
            Self {
                engine,
                seen: Log::new(),
                held: Vec::new(),
                refused: Vec::new(),
                heartbeat_delay: None,
                faults: Mutex::new(Vec::new()),
                unanswered: Vec::new(),
                hung: Vec::new(),
                stalled: Vec::new(),
                late: None,
                requests: Log::new(),
                slow_to_make: None,
                made_first: Mutex::new(None),
                arrivals: Log::new(),
                made: Log::new(),
                follow: None,
                heartbeats: AtomicUsize::new(0),
                out: AtomicUsize::new(0),
            }
        }

        /// Whether a call is at the engine.
        pub(super) fn busy(&self) -> bool {
            self.out.load(Ordering::SeqCst) > 0
        }

        /// What a refused call answers.
        pub(super) fn refusal() -> OpError {
            OpError {
                kind: ErrorKind::ResourceExhausted,
                message: "the report is over the message limit".to_owned(),
                hint: None,
                reason: None,
            }
        }

        /// The fault the call meets, if one is set for its method and not yet met; noted.
        fn fault(&self, method: &str) -> Option<OpError> {
            let mut faults = self.faults.lock().expect("faults are not poisoned");
            let at = faults.iter().position(|(m, _)| *m == method)?;
            let (_, kind) = faults.remove(at);
            self.seen.push(format!("{method} {kind:?}"));
            Some(OpError {
                kind,
                message: format!("{method} met a fault"),
                hint: None,
                reason: None,
            })
        }

        /// Notes a call about to be passed on. Answers its heartbeat's number, if it is one.
        fn sent(&self, method: &str, request: &(dyn Any + Send + Sync)) -> usize {
            let mut at = String::new();
            if let Some((clock, origin)) = &self.follow {
                let now = millis(origin.elapsed());
                clock.set(Timestamp::from_millis(START + now));
                at = format!(" at {now}");
            }
            if let Some(claim) = request.downcast_ref::<ClaimRunRequest>() {
                let wait = claim.wait_seconds;
                self.seen.push(format!("claim, waiting {wait:?}"));
            }
            let mut heartbeat = 0;
            if request.is::<HeartbeatRequest>() {
                heartbeat = self.heartbeats.fetch_add(1, Ordering::SeqCst) + 1;
                self.seen.push(format!("heartbeat {heartbeat}{at}"));
            }
            if self.follow.is_some()
                && [
                    "begin_step",
                    "complete_step",
                    "fail_step",
                    "complete_run",
                    "fail_run",
                    "release_run",
                ]
                .contains(&method)
            {
                self.seen.push(format!("{method}{at}"));
            }
            heartbeat
        }

        async fn answered(&self, method: &str, answer: &(dyn Any + Send + Sync), heartbeat: usize) {
            if self.follow.is_some()
                && ["fail_step", "complete_run", "release_run"].contains(&method)
            {
                self.seen.push(format!("{method} answered"));
            }
            if let Some(claimed) = answer.downcast_ref::<Result<Option<Claim>, OpError>>() {
                let what = match claimed {
                    Ok(Some(_)) => "claimed",
                    Ok(None) => "claimed none",
                    Err(_) => "claim refused",
                };
                self.seen.push(what.to_owned());
            }
            let renewed = answer.downcast_ref::<Result<HeartbeatResponse, OpError>>();
            if let Some(renewed) = renewed {
                if self.held.contains(&heartbeat) {
                    self.seen.push(format!("heartbeat {heartbeat} held"));
                    self.forever(heartbeat).await;
                }
                let lease = match renewed {
                    Ok(answer) => match answer.results.first() {
                        Some(Ok(until)) => format!("lease to {}", until.as_millis() - START),
                        other => format!("{other:?}"),
                    },
                    Err(error) => format!("{error}"),
                };
                self.seen.push(format!("heartbeat {heartbeat}: {lease}"));
            }
        }
    }

    impl Watched {
        /// Never ends; notes "heartbeat {heartbeat} given up" when dropped.
        async fn forever(&self, heartbeat: usize) {
            let _given_up = GivenUp(&self.seen, heartbeat);
            std::future::pending::<()>().await;
        }

        /// Sets the engine's clock to the time since the origin, in follow mode.
        pub(super) fn follow_clock(&self) {
            if let Some((clock, origin)) = &self.follow {
                clock.set(Timestamp::from_millis(START + millis(origin.elapsed())));
            }
        }

        /// Notes a call made; makes [`Self::slow_to_make`]'s call slowly.
        fn make(&self, method: &'static str) {
            self.made.push(method.to_owned());
            let Some((slow, ordinal)) = self.slow_to_make.filter(|(m, _)| *m == method) else {
                return;
            };
            let now = std::time::Instant::now();
            let first = *self
                .made_first
                .lock()
                .expect("unpoisoned")
                .get_or_insert(now);
            let made = self.made.all().iter().filter(|m| *m == slow).count();
            if made == ordinal {
                let made = first + Duration::from_millis(9_100);
                std::thread::sleep(made.saturating_duration_since(now));
            }
        }

        /// Notes a lease call's request as it arrives.
        fn arrived(&self, method: &str, request: &dyn std::fmt::Debug) {
            const LEASE_CALLS: [&str; 6] = [
                "begin_step",
                "complete_step",
                "fail_step",
                "complete_run",
                "fail_run",
                "release_run",
            ];
            if LEASE_CALLS.contains(&method) {
                self.requests.push(format!("{method}: {request:?}"));
            }
        }
    }

    /// Notes, when dropped, that its heartbeat's answer was given up.
    struct GivenUp<'a>(&'a Log<String>, usize);

    impl Drop for GivenUp<'_> {
        fn drop(&mut self) {
            self.0.push(format!("heartbeat {} given up", self.1));
        }
    }

    /// Notes, when dropped, that its call's answer was given up, with the time in follow mode.
    struct CallGivenUp<'a>(&'a Watched, &'static str);

    impl Drop for CallGivenUp<'_> {
        fn drop(&mut self) {
            let at = self.0.follow.as_ref().map_or(String::new(), |(_, origin)| {
                format!(" at {}", millis(origin.elapsed()))
            });
            self.0.seen.push(format!("{} given up{at}", self.1));
        }
    }

    /// A call at the engine, counted until it is answered or dropped.
    struct Out<'a>(&'a AtomicUsize);

    impl<'a> Out<'a> {
        fn new(out: &'a AtomicUsize) -> Self {
            out.fetch_add(1, Ordering::SeqCst);
            Self(out)
        }
    }

    impl Drop for Out<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    macro_rules! watched {
        ($($service:ident {
            $($method:ident $variant:ident: $request:ty | wire::$wire_request:ident
                => $answer:ty | $wire_answer:ident,
                scope $scope:ident, $effect:ident;)*
        })*) => {
            impl Operations for Watched {
                $($(
                    fn $method(
                        &self,
                        call: &Call,
                        request: $request,
                    ) -> impl Future<Output = Result<$answer, OpError>> + Send {
                        self.make(stringify!($method));
                        async move {
                            let method = stringify!($method);
                            if self.slow_to_make.is_some_and(|(m, _)| m == method) {
                                self.arrivals.push(std::time::Instant::now());
                            }
                            self.arrived(method, &request);
                            if self.refused.contains(&method) {
                                return Err(Self::refusal());
                            }
                            let fault = self.fault(method);
                            if let Some(fault) =
                                fault.clone().filter(|f| f.kind == ErrorKind::Unavailable)
                            {
                                return Err(fault);
                            }
                            if let (Some(delay), "heartbeat") = (self.heartbeat_delay, method) {
                                tokio::time::sleep(delay).await;
                            }
                            let heartbeat = self.sent(method, &request);
                            if self.stalled.contains(&heartbeat) {
                                self.seen.push(format!("heartbeat {heartbeat} stalled"));
                                self.forever(heartbeat).await;
                            }
                            let late = self.late.filter(|(n, ..)| *n == heartbeat);
                            let origin = self.follow.as_ref().map(|(_, origin)| *origin);
                            if let (Some((_, reach, _)), Some(origin)) = (late, origin) {
                                tokio::time::sleep_until(origin + reach).await;
                                self.follow_clock();
                            }
                            let out = Out::new(&self.out);
                            let answer = self.engine.$method(call, request).await;
                            drop(out);
                            if let (Some((_, _, answer_at)), Some(origin)) = (late, origin) {
                                tokio::time::sleep_until(origin + answer_at).await;
                            }
                            self.answered(method, &answer, heartbeat).await;
                            if self.unanswered.contains(&method) {
                                let note = format!("{method} unanswered");
                                let call = 1 + self.seen.all().iter().filter(|n| **n == note).count();
                                self.seen.push(note);
                                if call == 1 || self.hung.contains(&method) {
                                    let _given_up = CallGivenUp(self, method);
                                    std::future::pending::<()>().await;
                                }
                                return Err(OpError {
                                    kind: ErrorKind::Unknown,
                                    message: format!("{method}'s answer was lost, call {call}"),
                                    hint: None,
                                    reason: None,
                                });
                            }
                            match fault {
                                Some(lost) => Err(lost),
                                None => answer,
                            }
                        }
                    }
                )*)*
            }
        };
    }

    for_each_operation!(watched);
}

/// A duration in whole milliseconds.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).expect("a scenario lasts minutes")
}

/// Counts how often a step's work runs.
#[derive(Clone, Default)]
struct Count(Arc<AtomicU32>);

impl Count {
    fn add(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    fn get(&self) -> u32 {
        self.0.load(Ordering::SeqCst)
    }
}

/// What the loop's task records, in order, for the scenario to read.
#[derive(Clone)]
struct Log<T>(Arc<Mutex<Vec<T>>>);

impl<T: Clone> Log<T> {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    fn push(&self, value: T) {
        self.0.lock().expect("unpoisoned").push(value);
    }

    fn all(&self) -> Vec<T> {
        self.0.lock().expect("unpoisoned").clone()
    }

    /// Everything recorded, once there are at least `n` entries.
    async fn wait(&self, n: usize) -> Vec<T> {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        loop {
            let all = self.all();
            if all.len() >= n {
                return all;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} of {n} recorded after {PATIENCE:?}",
                all.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// What a step's work reaches beyond its own step: the engine, as another caller, and the clock.
#[derive(Clone)]
struct Hands {
    engine: Arc<Engine>,
    call: Arc<Call>,
    clock: ManualClock,
}

impl Hands {
    /// A claim of the run's function by another executor, which does not wait.
    async fn rival_claim(&self, function: &str) -> Option<Claim> {
        let request = ClaimRunRequest {
            functions: vec![format!("{function}@v1")],
            lease_seconds: Some(10),
            wait_seconds: Some(0),
        };
        self.engine
            .claim_run(&self.call, request)
            .await
            .expect("the claim is answered")
    }

    /// Fires what is due, and answers how many runs it fired.
    async fn fire(&self) -> u32 {
        let fired = self.engine.fire_due(FireLimit::MAX).await;
        fired.expect("the fire commits").fired
    }
}

/// A sleep ends the execution; the next replays the recorded output and the recorded failure
/// without doing their work again, answers the body with them as the first did, and completes
/// the sleep and the run.
async fn replays_recorded_steps_across_a_sleep() {
    let rig = Rig::open().await;
    rig.put(function("order")).await;
    let (reserved, charged, answers) = (Count::default(), Count::default(), Log::new());
    let sleeps = Log::new();
    let (r, c, a, z) = (
        reserved.clone(),
        charged.clone(),
        answers.clone(),
        sleeps.clone(),
    );
    let executor = executor(&rig).function("order", "v1", move |mut execution| {
        let (reserved, charged, answered, sleeping) = (r.clone(), c.clone(), a.clone(), z.clone());
        let number = execution.claim().lease.execution;
        async move {
            let table = execution
                .step("reserve", None, |_| async move {
                    reserved.add();
                    Ok(br#""table 4""#.to_vec())
                })
                .await?;
            answered.push(format!("{number} reserve: {}", text(&table)));
            let paid = execution
                .step("charge", None, |_| async move {
                    charged.add();
                    Err(Failure::final_failure("card declined"))
                })
                .await;
            let paid = match paid {
                Err(Stop::StepFailed { position, error }) => {
                    let failed = format!("{position} {}", error.message);
                    answered.push(format!("{number} charge failed: {failed}"));
                    "at the counter"
                }
                Ok(_) => "by card",
                Err(other) => return Err(other),
            };
            let slept = execution.sleep("cool-off", 60).await;
            sleeping.push(slept.clone());
            slept?;
            Ok(format!(r#""pay {paid}""#).into_bytes())
        }
    });
    let served = rig.serve(executor);
    let run_id = rig.start("order").await;
    rig.until(&run_id, "sleeping").await;
    rig.clock.step(60_000);
    rig.until(&run_id, "completed").await;
    assert_eq!(
        (reserved.get(), charged.get()),
        (1, 1),
        "each work ran once"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 reserve",
            r#"1 completed 1: "table 4""#,
            "1 began 2 charge",
            "1 failed 2, attempt 1, final: card declined",
            "1 began 3 cool-off to sleep",
            "released 1",
            "claimed 2",
            "2 completed 3: null",
            r#"2 completed the run: "pay at the counter""#,
        ]
    );
    assert_eq!(
        answers.all(),
        [
            r#"1 reserve: "table 4""#,
            "1 charge failed: 2 card declined",
            r#"2 reserve: "table 4""#,
            "2 charge failed: 2 card declined",
        ],
        "the replay answered the body as the first execution was answered"
    );
    let due_at = Timestamp::from_millis(START + 60_000);
    assert_eq!(
        sleeps.all(),
        [Err(Stop::Over(Over::Slept(due_at))), Ok(())],
        "the sleep ended the first execution and completed in the second"
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (
            RunStatus::Completed,
            Some(r#""pay at the counter""#.to_owned())
        )
    );
    rig.close(served).await;
}

/// A claim waits for a due run: sent before the run is started, it takes the run when it starts,
/// and the loop's next claim waits in turn.
async fn takes_a_run_started_while_its_claim_waits() {
    let rig = Rig::open().await;
    rig.put(function("greet")).await;
    let watched = Arc::new(rig.watched());
    let executor = executor_on(Arc::clone(&watched), &rig)
        .wait_seconds(20)
        .function("greet", "v1", |mut execution| async move {
            execution
                .step("hello", None, |_| async { Ok(br#""hi""#.to_vec()) })
                .await
        });
    let served = rig.serve(executor);
    assert_eq!(watched.seen.wait(1).await, ["claim, waiting Some(20)"]);
    let run_id = rig.start("greet").await;
    rig.until(&run_id, "completed").await;
    assert_eq!(
        watched.seen.wait(3).await,
        [
            "claim, waiting Some(20)",
            "claimed",
            "claim, waiting Some(20)"
        ],
        "the waiting claim took the run"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 hello",
            r#"1 completed 1: "hi""#,
            r#"1 completed the run: "hi""#,
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""hi""#.to_owned()))
    );
    drop(watched);
    rig.close(served).await;
}

/// A step's work that fails is reported, retried after the policy's delay, and run again with
/// the next attempt.
async fn retries_a_failed_step() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        first_delay_seconds: Some(1),
        ..function("brew")
    })
    .await;
    let (attempts, answers) = (Log::new(), Log::new());
    let (seen, answered) = (attempts.clone(), answers.clone());
    let executor = executor(&rig).function("brew", "v1", move |mut execution| {
        let (seen, answered) = (seen.clone(), answered.clone());
        async move {
            let answer = execution
                .step("heat", None, |attempt| async move {
                    seen.push(attempt.number);
                    match attempt.number {
                        1 => Err(Failure::retryable("the machine is cold")),
                        _ => Ok(br#""hot""#.to_vec()),
                    }
                })
                .await;
            answered.push(answer.clone());
            answer
        }
    });
    let served = rig.serve(executor);
    let run_id = rig.start("brew").await;
    rig.until(&run_id, "retry_delay").await;
    let due_at = rig.run(&run_id).await.due_at.expect("a retry is due");
    // The delay is a second, give or take a tenth.
    rig.clock.step(1_100);
    rig.until(&run_id, "completed").await;
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 heat",
            "1 failed 1, attempt 1, retried: the machine is cold",
            "claimed 2",
            "2 began 1 heat",
            r#"2 completed 1: "hot""#,
            r#"2 completed the run: "hot""#,
        ]
    );
    assert_eq!(attempts.all(), [1, 2]);
    assert_eq!(
        answers.all(),
        [
            Err(Stop::Over(Over::Retry(due_at))),
            Ok(br#""hot""#.to_vec())
        ],
        "the failed attempt was answered with its retry"
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""hot""#.to_owned()))
    );
    rig.close(served).await;
}

/// A step's final failure the body passes on ends the run with the step's error; a body's own
/// final failure ends it with the body's; a call the engine refuses for a reason other than
/// `Conflict` is reported as a body failure, so the policy retries the run.
async fn reports_how_a_body_fails() {
    let rig = Rig::open().await;
    for name in ["charge", "pick", "label", "export", "fits", "audit"] {
        rig.put(function(name)).await;
    }
    let executor = executor(&rig)
        .function("charge", "v1", |mut execution| async move {
            execution
                .step("card", None, |_| async {
                    Err(Failure::final_failure("card declined"))
                })
                .await
        })
        .function("pick", "v1", |_| async {
            Err(Stop::Failed(Failure::final_failure("out of stock")))
        })
        .function("label", "v1", |mut execution| async move {
            // A step name has 1 to 256 bytes: the begin is refused `Invalid`.
            execution
                .step("", None, |_| async { Ok(b"null".to_vec()) })
                .await
        })
        .function("export", "v1", |_| async {
            // A JSON string one byte over the limit, which the loop does not send.
            Ok(format!(r#""{}""#, "a".repeat(MAX_DATA_BYTES - 1)).into_bytes())
        })
        .function("fits", "v1", |_| async {
            // A JSON string at the limit, which the loop sends.
            Ok(format!(r#""{}""#, "a".repeat(MAX_DATA_BYTES - 2)).into_bytes())
        })
        .function("audit", "v1", |_| async {
            // A code in the engine's own namespace: the report is refused `Invalid`.
            Err(Stop::Failed(Failure {
                code: Some("ironflowx.audit".to_owned()),
                ..Failure::final_failure("the books do not balance")
            }))
        });
    let served = rig.serve(executor);
    let (charge, pick, label, export, fits, audit) = (
        rig.start("charge").await,
        rig.start("pick").await,
        rig.start("label").await,
        rig.start("export").await,
        rig.start("fits").await,
        rig.start("audit").await,
    );
    rig.until(&charge, "failed").await;
    rig.until(&pick, "failed").await;
    rig.until(&label, "retry_delay").await;
    rig.until(&export, "failed").await;
    rig.until(&fits, "completed").await;
    rig.until(&audit, "failed").await;
    let at_limit = format!(r#""{}""#, "a".repeat(MAX_DATA_BYTES - 2)).into_bytes();
    assert!(
        rig.run(&fits).await.output == Some(at_limit),
        "the output at the limit was stored whole"
    );
    assert_eq!(
        rig.journal(&charge).await,
        [
            "created",
            "claimed 1",
            "1 began 1 card",
            "1 failed 1, attempt 1, final: card declined",
            "1 failed the run: card declined",
        ],
        "the run failed with its step's error"
    );
    assert_eq!(
        rig.run(&charge)
            .await
            .error
            .and_then(|e| e.step)
            .map(|s| s.position),
        Some(1),
        "the run's error is the step's"
    );
    assert_eq!(
        rig.journal(&pick).await,
        ["created", "claimed 1", "1 failed the run: out of stock"]
    );
    assert_eq!(
        rig.journal(&label).await,
        [
            "created",
            "claimed 1",
            "1 failed the body, attempt 1: a call failed: Invalid: a step name is 1 to 256 \
             bytes with no control character",
        ]
    );
    let oversized = format!(
        "the run's output is {} bytes, over the limit of {MAX_DATA_BYTES}",
        MAX_DATA_BYTES + 1
    );
    assert_eq!(
        rig.journal(&export).await,
        [
            "created".to_owned(),
            "claimed 1".to_owned(),
            format!("1 failed the run: {oversized}"),
        ],
        "the oversized output ended the run"
    );
    let refused = "the engine refused the run's report: Invalid: an executor's error code cannot start with ironflowx.";
    assert_eq!(
        rig.journal(&audit).await,
        [
            "created".to_owned(),
            "claimed 1".to_owned(),
            format!("1 failed the run: {refused}"),
        ],
        "the refused report ended the run"
    );
    assert_eq!(
        [
            rig.outcome(&charge).await,
            rig.outcome(&pick).await,
            rig.outcome(&label).await,
            rig.outcome(&export).await,
            rig.outcome(&audit).await,
        ],
        [
            (RunStatus::Failed, Some("card declined".to_owned())),
            (RunStatus::Failed, Some("out of stock".to_owned())),
            (
                RunStatus::Queued,
                Some(
                    "a call failed: Invalid: a step name is 1 to 256 bytes with no control \
                     character"
                        .to_owned()
                )
            ),
            (RunStatus::Failed, Some(oversized)),
            (RunStatus::Failed, Some(refused.to_owned())),
        ]
    );
    rig.close(served).await;
}

/// A run report the engine refuses `Invalid`, whose failure report is refused in turn: the loop
/// hands the run back and ends on the second refusal, the one that left the run unended.
async fn hands_back_a_run_whose_failure_report_is_refused() {
    let rig = Rig::open().await;
    rig.put(function("sign")).await;
    let mut watched = rig.watched();
    watched.refused = vec!["fail_run"];
    let executor = executor_on(Arc::new(watched), &rig).function("sign", "v1", |_| async {
        // Not JSON: `CompleteRun` is refused `Invalid`.
        Ok(b"{".to_vec())
    });
    let served = rig.serve(executor);
    let run_id = rig.start("sign").await;
    assert_eq!(
        ended(served).await,
        watched::Watched::refusal(),
        "the loop ended on the failure report's refusal"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        ["created", "claimed 1", "released 1"],
        "the run was handed back"
    );
    assert_eq!(rig.outcome(&run_id).await, (RunStatus::Queued, None));
    rig.shut().await;
}

/// Tokio's clock for a scenario on it, paused and held still: tokio moves it only when the
/// scenario does, in [`drive`]. The engine's clock follows it (see [`watched::Watched`]), so a
/// renewal costs no real time.
struct Driven {
    /// A blocking task, which keeps tokio from advancing a paused clock on its own, runs until
    /// this is dropped. Left to itself, tokio would advance it whenever its tasks all wait, as
    /// they do while the engine commits on its own thread.
    hold: std::sync::mpsc::Sender<()>,
    origin: tokio::time::Instant,
}

impl Driven {
    /// Hands the clock back to real time.
    fn release(self) {
        drop(self.hold);
        tokio::time::resume();
    }
}

/// Pauses tokio's clock and watches the engine with its clock following tokio's.
async fn following(rig: &Rig) -> (watched::Watched, Driven) {
    tokio::time::pause();
    // Tokio rounds a timer's deadline up to its next millisecond: a sleep, which it ends on one,
    // starts the clocks there, so most timers round the same way every run; a scenario whose
    // times still move by one says so where it asserts them.
    tokio::time::sleep(Duration::from_millis(1)).await;
    let (hold, held) = std::sync::mpsc::channel::<()>();
    tokio::task::spawn_blocking(move || held.recv());
    let origin = tokio::time::Instant::now();
    let mut watched = rig.watched();
    watched.follow = Some((rig.clock.clone(), origin));
    (watched, Driven { hold, origin })
}

/// Moves tokio's clock a millisecond at a time, each time once every task waits and no call is
/// at the engine, until the watched engine notes `until`. The run must be due before the loop
/// claims: a claim that waits is a call out, so the clock would not move.
async fn drive(watched: &watched::Watched, driven: &Driven, until: &str) {
    drive_to(watched, driven, until, |noted| noted == until).await;
}

/// Drives as [`drive`] does, until the watched engine notes what `ends` holds for, `until`.
async fn drive_to(
    watched: &watched::Watched,
    driven: &Driven,
    until: &str,
    ends: impl Fn(&str) -> bool,
) {
    let started = std::time::Instant::now();
    loop {
        let seen = loop {
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            let seen = watched.seen.all();
            // In the order noted: the first that ends the drive decides it.
            for noted in &seen {
                if ends(noted) {
                    return;
                }
                assert!(
                    noted != RIVAL_CLAIMED,
                    "the rival took the run before {until} was noted: {seen:?}"
                );
                assert!(
                    noted != "complete_run answered",
                    "the run completed before {until} was noted: {seen:?}"
                );
                // No driven scenario's body fails, so a run failure is the loop's own mistake.
                assert!(
                    !noted.starts_with("fail_run at"),
                    "the run failed before {until} was noted: {seen:?}"
                );
            }
            if !watched.busy() {
                break seen;
            }
            // A claim that waits, once the run is no longer due, is out until the loop stops.
            assert!(
                started.elapsed() < PATIENCE,
                "{until} not noted, and a call still out, after {PATIENCE:?}: {seen:?}"
            );
            std::thread::sleep(Duration::from_micros(100));
        };
        assert!(
            driven.origin.elapsed() < Duration::from_secs(60),
            "{until} not noted after a minute: {seen:?}"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
    }
}

/// What a step's work notes when it is dropped.
const WORK_DROPPED: &str = "the work was dropped";

/// Notes [`WORK_DROPPED`] when dropped.
struct DropNote(Log<String>);

impl Drop for DropNote {
    fn drop(&mut self) {
        self.0.push(WORK_DROPPED.to_owned());
    }
}

/// The `Conflict` a timed-out execution's calls answer.
fn timed_out() -> OpError {
    OpError {
        kind: ErrorKind::Conflict,
        message: "this execution timed out".to_owned(),
        hint: Some("this execution timed out: stop working on this run".to_owned()),
        reason: None,
    }
}

/// Checks that once the step began the watched loop sent nothing on its lease but renewals, and
/// that what it noted last is `last(0)`, or `last(1)` where tokio fired the deadline's timer a
/// millisecond later (see [`following`]).
fn reported_nothing(watched: &watched::Watched, last: impl Fn(i64) -> Vec<String>) {
    let noted = renewals(watched);
    assert!(
        noted[1..]
            .iter()
            .all(|n| n.starts_with("heartbeat ") || n == WORK_DROPPED),
        "only renewals followed the begin: {noted:?}"
    );
    let tail = &noted[noted.len().saturating_sub(last(0).len())..];
    assert!(
        last(0) == tail || last(1) == tail,
        "the loop renewed past the deadline as expected: {noted:?}"
    );
}

/// What a rival's claim notes when it takes the run, which ends a [`drive`].
const RIVAL_CLAIMED: &str = "the rival claimed the run";

/// A claim of `function` by another executor, through `watched`, which does not wait: notes
/// [`RIVAL_CLAIMED`] if it takes the run, and "the rival found the run held" if not.
async fn rival(watched: &watched::Watched, call: &Call, function: &str) {
    let request = ClaimRunRequest {
        functions: vec![function.to_owned()],
        lease_seconds: Some(10),
        wait_seconds: Some(0),
    };
    let claimed = watched.claim_run(call, request).await;
    let noted = match claimed.expect("the claim is answered") {
        Some(_) => RIVAL_CLAIMED,
        None => "the rival found the run held",
    };
    watched.seen.push(noted.to_owned());
}

/// What the watched engine noted but claims, from the first step's begin, with times since then.
/// Tokio fires a timer in the millisecond after its deadline, so a time a timer set is mostly
/// one millisecond on for each timer in turn.
fn renewals(watched: &watched::Watched) -> Vec<String> {
    let noted: Vec<String> = watched.seen.all();
    let begun = noted
        .iter()
        .find_map(|n| n.strip_prefix("begin_step at "))
        .expect("a step began");
    let begun: i64 = begun.parse().expect("a time");
    noted
        .iter()
        .filter(|n| !n.starts_with("claim") && !n.ends_with(" answered"))
        .map(|n| {
            // Each time, the last word but a lease's, moves to the step's begin.
            let (what, at) = n.rsplit_once(' ').expect("two words");
            match (
                at.parse::<i64>(),
                what.ends_with(" at") || what.ends_with(" to"),
            ) {
                (Ok(ms), true) => format!("{what} {}", ms - begun),
                _ => n.clone(),
            }
        })
        .collect()
}

/// The loop renews the lease every `renew_after_seconds` while a long step's work runs, each
/// renewal moving the lease to its time plus the lease's length.
async fn renews_the_lease_during_a_long_step() {
    let rig = Rig::open().await;
    rig.put(function("long")).await;
    let (watched, driven) = following(&rig).await;
    let watched = Arc::new(watched);
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("long", "v1", |mut execution| async move {
            execution
                .step("long", None, |_| async {
                    tokio::time::sleep(Duration::from_secs(7)).await;
                    Ok(br#""done""#.to_vec())
                })
                .await
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("long").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "complete_run answered").await;
    assert_eq!(
        renewals(&watched),
        [
            "begin_step at 0",
            "heartbeat 1 at 3001",
            "heartbeat 1: lease to 13001",
            "heartbeat 2 at 6001",
            "heartbeat 2: lease to 16001",
            "complete_step at 7001",
            "complete_run at 7001",
        ],
        "a renewal every third of the lease"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 long",
            r#"1 completed 1: "done""#,
            r#"1 completed the run: "done""#,
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""done""#.to_owned()))
    );
    driven.release();
    drop(watched);
    rig.close(served).await;
}

/// A renewal whose answer never comes gives way to the next one a period later, so the lease
/// holds against a rival's claim; and it does not hold back a step whose work is done.
async fn keeps_renewing_while_a_renewal_is_unanswered() {
    let rig = Rig::open().await;
    rig.put(function("hold")).await;
    let (mut watched, driven) = following(&rig).await;
    // The first of each step's.
    watched.held = vec![1, 5];
    let watched = Arc::new(watched);
    let (watching, call) = (Arc::clone(&watched), Arc::clone(&rig.scenario));
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("hold", "v1", move |mut execution| {
            let (watched, call) = (Arc::clone(&watching), Arc::clone(&call));
            async move {
                execution
                    .step("keep", None, |_| async move {
                        // Past the claim's lease, which only the later renewals moved.
                        tokio::time::sleep(Duration::from_millis(12_500)).await;
                        rival(&watched, &call, "hold@v1").await;
                        Ok(b"1".to_vec())
                    })
                    .await?;
                execution
                    .step("quick", None, |_| async {
                        tokio::time::sleep(Duration::from_secs(4)).await;
                        Ok(b"2".to_vec())
                    })
                    .await
            }
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("hold").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "complete_run answered").await;
    assert_eq!(
        renewals(&watched),
        [
            "begin_step at 0",
            "heartbeat 1 at 3001",
            "heartbeat 1 held",
            "heartbeat 2 at 6001",
            "heartbeat 2: lease to 16001",
            "heartbeat 3 at 9001",
            "heartbeat 3: lease to 19001",
            "heartbeat 4 at 12001",
            "heartbeat 4: lease to 22001",
            "the rival found the run held",
            "heartbeat 1 given up",
            "complete_step at 12501",
            "begin_step at 12501",
            "heartbeat 5 at 15502",
            "heartbeat 5 held",
            "heartbeat 5 given up",
            "complete_step at 16502",
            "complete_run at 16502",
        ],
        "the renewals went on past the unanswered one"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 keep",
            "1 completed 1: 1",
            "1 began 2 quick",
            "1 completed 2: 2",
            "1 completed the run: 2",
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some("2".to_owned()))
    );
    driven.release();
    drop(watched);
    rig.close(served).await;
}

/// Renewals slower to reach the engine than the time between them are each sent on time and
/// none is given up, so the lease holds against a rival's claim.
async fn keeps_renewing_while_renewals_are_slow() {
    let rig = Rig::open().await;
    rig.put(function("slowly")).await;
    let (mut watched, driven) = following(&rig).await;
    // Longer than a third of the lease.
    watched.heartbeat_delay = Some(Duration::from_secs(4));
    let watched = Arc::new(watched);
    let (watching, call) = (Arc::clone(&watched), Arc::clone(&rig.scenario));
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("slowly", "v1", move |mut execution| {
            let (watched, call) = (Arc::clone(&watching), Arc::clone(&call));
            async move {
                execution
                    .step("slowly", None, |_| async move {
                        // Past the claim's lease, which only the slow renewals moved.
                        tokio::time::sleep(Duration::from_millis(12_500)).await;
                        rival(&watched, &call, "slowly@v1").await;
                        Ok(b"1".to_vec())
                    })
                    .await
            }
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("slowly").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "complete_run answered").await;
    assert_eq!(
        renewals(&watched),
        [
            "begin_step at 0",
            // Sent at 3001 and 6001, each four seconds on the way; the third, sent at 9001, is
            // still on its way when the work ends.
            "heartbeat 1 at 7002",
            "heartbeat 1: lease to 17002",
            "heartbeat 2 at 10002",
            "heartbeat 2: lease to 20002",
            "the rival found the run held",
            "complete_step at 12501",
            "complete_run at 12501",
        ],
        "each slow renewal reached the engine"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 slowly",
            "1 completed 1: 1",
            "1 completed the run: 1",
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some("1".to_owned()))
    );
    driven.release();
    drop(watched);
    rig.close(served).await;
}

/// A run's report refused for a reason other than `Conflict` or `Invalid` would likely be refused
/// again: the loop hands the run back, so it is due at once, and ends on that refusal.
async fn hands_back_a_run_whose_report_is_refused() {
    let rig = Rig::open().await;
    rig.put(function("send")).await;
    let mut watched = rig.watched();
    watched.refused = vec!["complete_run"];
    let executor =
        executor_on(Arc::new(watched), &rig).function("send", "v1", |mut execution| async move {
            execution
                .step("pack", None, |_| async { Ok(br#""parcel""#.to_vec()) })
                .await
        });
    let served = rig.serve(executor);
    let run_id = rig.start("send").await;
    assert_eq!(
        ended(served).await,
        watched::Watched::refusal(),
        "the loop ended on the refused report"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 pack",
            r#"1 completed 1: "parcel""#,
            "released 1",
        ],
        "the run was handed back"
    );
    assert_eq!(rig.outcome(&run_id).await, (RunStatus::Queued, None));
    rig.shut().await;
}

/// A later claim takes a run whose lease lapsed: the execution no longer holds the run, the step's
/// report answers `Conflict`, and the loop stops working on the run without reporting anything
/// more.
async fn stops_when_a_later_claim_takes_the_run() {
    let rig = Rig::open().await;
    rig.put(function("slow")).await;
    let (answers, taken, holds) = (Log::new(), Log::new(), Log::new());
    let (hands, answered, took, held) =
        (rig.hands(), answers.clone(), taken.clone(), holds.clone());
    let executor = executor(&rig)
        // The longest lease: its renewal, after a third of it, never comes in the scenario.
        .lease_seconds(900)
        .function("slow", "v1", move |mut execution| {
            let (hands, answered, took, held) =
                (hands.clone(), answered.clone(), took.clone(), held.clone());
            async move {
                let answer = execution
                    .step("slow", None, |attempt| async move {
                        // Past the lease, and the open plus the lease's length.
                        hands.clock.step(901_000);
                        let claim = hands.rival_claim("slow").await;
                        took.push(claim.expect("the lapsed lease is taken").lease.to_string());
                        // Running still, at the rival's execution.
                        held.push(attempt.holds().await.expect("the run reads"));
                        Ok(br#""late""#.to_vec())
                    })
                    .await;
                answered.push(answer.clone());
                answer
            }
        });
    let served = rig.serve(executor);
    let run_id = rig.start("slow").await;
    assert_eq!(
        answers.wait(1).await,
        [Err(Stop::Over(Over::Conflict(OpError {
            kind: ErrorKind::Conflict,
            message: "the lease is not the run's current execution".to_owned(),
            hint: Some("this execution was superseded: stop working on this run".to_owned()),
            reason: None,
        })))],
        "the step's report met the fence"
    );
    assert_eq!(
        holds.all(),
        [false],
        "the execution no longer holds the run"
    );
    // The rival finishes the run.
    let lease = taken.wait(1).await.remove(0);
    let begun = rig
        .engine
        .begin_step(
            &rig.scenario,
            BeginStepRequest {
                lease: lease.clone(),
                position: 1,
                name: "slow".to_owned(),
                ..BeginStepRequest::default()
            },
        )
        .await;
    assert_eq!(
        begun,
        Ok(BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        })
    );
    let output = Some(br#""rival""#.to_vec());
    let request = CompleteStepRequest {
        lease: lease.clone(),
        position: 1,
        output: output.clone(),
    };
    rig.engine
        .complete_step(&rig.scenario, request)
        .await
        .expect("recorded");
    let request = CompleteRunRequest {
        lease,
        steps: 1,
        output,
    };
    rig.engine
        .complete_run(&rig.scenario, request)
        .await
        .expect("completed");
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 slow",
            "claimed 2, 1 lost",
            "2 began 1 slow",
            r#"2 completed 1: "rival""#,
            r#"2 completed the run: "rival""#,
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""rival""#.to_owned()))
    );
    rig.close(served).await;
}

/// A fired step timeout ends the execution: its report answers `Conflict`, and the next
/// execution runs the step's next attempt.
async fn stops_when_a_step_times_out() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(30),
        first_delay_seconds: Some(1),
        ..function("roast")
    })
    .await;
    let (answers, fires) = (Log::new(), Log::new());
    let (hands, answered, fired) = (rig.hands(), answers.clone(), fires.clone());
    // The loop's clock stands still, so the engine's fired timeout alone ends the attempt.
    let start = rig.clock.now();
    let executor =
        executor(&rig)
            .clock(move || start)
            .function("roast", "v1", move |mut execution| {
                let (hands, answered, fired) = (hands.clone(), answered.clone(), fired.clone());
                async move {
                    let answer = execution
                        .step("roast", None, |attempt| async move {
                            if attempt.number == 1 {
                                // Past the step's deadline, and the open plus the lease's length.
                                hands.clock.step(61_000);
                                fired.push(hands.fire().await);
                            }
                            Ok(format!(r#""attempt {}""#, attempt.number).into_bytes())
                        })
                        .await;
                    answered.push(answer.clone());
                    answer
                }
            });
    let served = rig.serve(executor);
    let run_id = rig.start("roast").await;
    rig.until(&run_id, "retry_delay").await;
    rig.clock.step(1_100);
    rig.until(&run_id, "completed").await;
    assert_eq!(fires.all(), [1]);
    assert_eq!(
        answers.all(),
        [
            Err(Stop::Over(Over::Conflict(OpError {
                kind: ErrorKind::Conflict,
                message: "this execution timed out".to_owned(),
                hint: Some("this execution timed out: stop working on this run".to_owned()),
                reason: None,
            }))),
            Ok(br#""attempt 2""#.to_vec()),
        ],
        "the timed-out execution's report met the fence"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 roast with a deadline",
            "1 failed 1, attempt 1, retried: ironflowx.step_timed_out",
            "claimed 2",
            "2 began 1 roast with a deadline",
            r#"2 completed 1: "attempt 2""#,
            r#"2 completed the run: "attempt 2""#,
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""attempt 2""#.to_owned()))
    );
    rig.close(served).await;
}

/// A step's work forwards a piece only while its execution holds the run: after a relabel ends
/// the execution, it forwards none. The work then never ends: the loop's next renewal answers
/// `Conflict`, and the loop drops the work.
async fn forwards_pieces_only_while_it_holds_the_run() {
    let rig = Rig::open().await;
    rig.put(function("reply")).await;
    let (answers, shown) = (Log::new(), Log::new());
    let (hands, answered, reader) = (rig.hands(), answers.clone(), shown.clone());
    let executor =
        executor(&rig)
            .lease_seconds(10)
            .function("reply", "v1", move |mut execution| {
                let (hands, answered, reader) = (hands.clone(), answered.clone(), reader.clone());
                let run_id = execution.claim().lease.run.to_string();
                async move {
                    let answer = execution
                        .step("reply", None, |attempt| async move {
                            for piece in ["Hel", "lo"] {
                                if piece == "lo" {
                                    let request = RelabelRunRequest {
                                        run_id: run_id.clone(),
                                        code: "v2".to_owned(),
                                        if_unheld: false,
                                    };
                                    hands
                                        .engine
                                        .relabel_run(&hands.call, request)
                                        .await
                                        .expect("moved");
                                }
                                if attempt.holds().await.expect("the run reads") {
                                    reader.push(piece);
                                }
                            }
                            std::future::pending().await
                        })
                        .await;
                    answered.push(answer.clone());
                    answer
                }
            });
    let served = rig.serve(executor);
    let run_id = rig.start("reply").await;
    assert_eq!(
        answers.wait(1).await,
        [Err(Stop::Over(Over::Conflict(OpError {
            kind: ErrorKind::Conflict,
            message: "the execution is over".to_owned(),
            hint: Some("this execution is over".to_owned()),
            reason: None,
        })))]
    );
    assert_eq!(shown.all(), ["Hel"], "the reader saw the first piece alone");
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 reply",
            "relabelled v1 to v2, ending Some(1)",
        ]
    );
    assert_eq!(rig.outcome(&run_id).await, (RunStatus::Queued, None));
    assert_eq!(rig.run(&run_id).await.code, "v2");
    rig.close(served).await;
}

/// A sleep the engine answers with `run` fails its step for good with `sleep_unsupported`, and
/// the body passing that on fails the run. Here the position was begun as work under `v1`, and
/// the run relabelled to `v2` sleeps there.
async fn fails_a_sleep_answered_with_run() {
    let rig = Rig::open().await;
    rig.put(function("nap")).await;
    let hands = rig.hands();
    let executor = executor(&rig)
        .function("nap", "v1", move |mut execution| {
            let hands = hands.clone();
            let run_id = execution.claim().lease.run.to_string();
            async move {
                execution
                    .step("wait", None, |_| async move {
                        let request = RelabelRunRequest {
                            run_id,
                            code: "v2".to_owned(),
                            if_unheld: false,
                        };
                        let relabelled = hands.engine.relabel_run(&hands.call, request).await;
                        relabelled.expect("moved");
                        Ok(b"null".to_vec())
                    })
                    .await
            }
        })
        .function("nap", "v2", |mut execution| async move {
            execution.sleep("wait", 60).await?;
            Ok(b"null".to_vec())
        });
    let served = rig.serve(executor);
    let run_id = rig.start("nap").await;
    rig.until(&run_id, "failed").await;
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created".to_owned(),
            "claimed 1".to_owned(),
            "1 began 1 wait".to_owned(),
            "relabelled v1 to v2, ending Some(1)".to_owned(),
            "claimed 2".to_owned(),
            // Begun as work, as the step `v1` began.
            "2 began 1 wait".to_owned(),
            format!("2 failed 1, attempt 1, final: {SLEEP_UNSUPPORTED}"),
            format!("2 failed the run: {SLEEP_UNSUPPORTED}"),
        ],
        "the sleep answered with run failed its step"
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Failed, Some(SLEEP_UNSUPPORTED.to_owned()))
    );
    assert_eq!(
        rig.run(&run_id).await.error.map(|e| e.message),
        Some(
            "the engine answered a sleep with run: it predates sleeps, or the position was \
             begun as work"
                .to_owned()
        ),
        "the failure names both causes"
    );
    rig.close(served).await;
}

/// A run timeout fired between two steps ends the run: the next step is answered `ended`, its work
/// does not run, and the loop reports nothing.
async fn stops_when_the_run_has_ended() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        run_timeout_seconds: Some(60),
        ..function("tab")
    })
    .await;
    let (answers, fires, closed) = (Log::new(), Log::new(), Count::default());
    let (hands, answered, fired, closing) =
        (rig.hands(), answers.clone(), fires.clone(), closed.clone());
    let executor = executor(&rig).function("tab", "v1", move |mut execution| {
        let (hands, answered, fired, closing) = (
            hands.clone(),
            answered.clone(),
            fired.clone(),
            closing.clone(),
        );
        async move {
            execution
                .step("open", None, |_| async { Ok(b"1".to_vec()) })
                .await?;
            hands.clock.step(61_000);
            fired.push(hands.fire().await);
            let answer = execution
                .step("close", None, |_| async move {
                    closing.add();
                    Ok(b"2".to_vec())
                })
                .await;
            answered.push(answer.clone());
            answer
        }
    });
    let served = rig.serve(executor);
    let run_id = rig.start("tab").await;
    let answers = answers.wait(1).await;
    assert_eq!(fires.all(), [1]);
    assert_eq!(closed.get(), 0, "the second step's work never ran");
    let deadline = START + 60_000;
    assert_eq!(
        answers,
        [Err(Stop::Over(Over::Ended(RunEnd {
            run_id: run_id.parse().expect("a run ID"),
            status: RunStatus::Failed,
            error: Some(RunError {
                code: Some("ironflowx.run_timed_out".to_owned()),
                message: format!("the run passed its deadline, {deadline} ms after the epoch"),
                step: None,
            }),
        })))],
        "the next step met the run's end"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 open",
            "1 completed 1: 1",
            "1 failed the run: ironflowx.run_timed_out",
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (
            RunStatus::Failed,
            Some("ironflowx.run_timed_out".to_owned())
        )
    );
    rig.close(served).await;
}

/// A drain ends claims alone: the loop finishes the run in hand, then its next claim is refused
/// and it stops.
async fn finishes_its_run_when_the_engine_drains() {
    let rig = Rig::open().await;
    rig.put(function("last")).await;
    let hands = rig.hands();
    let executor = executor(&rig).function("last", "v1", move |mut execution| {
        let hands = hands.clone();
        async move {
            execution
                .step("serve", None, |_| async move {
                    hands.engine.begin_drain();
                    Ok(br#""served""#.to_vec())
                })
                .await
        }
    });
    let served = rig.serve(executor);
    let run_id = rig.start("last").await;
    drained(served).await;
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 serve",
            r#"1 completed 1: "served""#,
            r#"1 completed the run: "served""#,
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""served""#.to_owned()))
    );
    rig.shut().await;
}

/// Renewals whose answers never come do not stop the next ones: with every slot taken by one,
/// the oldest is given up for a new renewal, which keeps the run from a later claim.
async fn keeps_renewing_while_every_renewal_is_unanswered() {
    let rig = Rig::open().await;
    rig.put(function("hold")).await;
    let (mut watched, driven) = following(&rig).await;
    watched.held = vec![1, 2, 3];
    let watched = Arc::new(watched);
    let (watching, call) = (Arc::clone(&watched), Arc::clone(&rig.scenario));
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("hold", "v1", move |mut execution| {
            let (watched, call) = (Arc::clone(&watching), Arc::clone(&call));
            async move {
                execution
                    .step("keep", None, |_| async move {
                        // Past the lease the third held renewal would have moved.
                        tokio::time::sleep(Duration::from_millis(20_500)).await;
                        rival(&watched, &call, "hold@v1").await;
                        Ok(b"1".to_vec())
                    })
                    .await
            }
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("hold").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "complete_run answered").await;
    assert_eq!(
        renewals(&watched),
        [
            "begin_step at 0",
            "heartbeat 1 at 3001",
            "heartbeat 1 held",
            "heartbeat 2 at 6001",
            "heartbeat 2 held",
            "heartbeat 3 at 9001",
            "heartbeat 3 held",
            // The oldest, given up for the fourth.
            "heartbeat 1 given up",
            "heartbeat 4 at 12001",
            "heartbeat 4: lease to 22001",
            "heartbeat 5 at 15001",
            "heartbeat 5: lease to 25001",
            "heartbeat 6 at 18001",
            "heartbeat 6: lease to 28001",
            "the rival found the run held",
            "heartbeat 2 given up",
            "heartbeat 3 given up",
            "complete_step at 20501",
            "complete_run at 20501",
        ],
        "a renewal was sent past the held ones"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 keep",
            "1 completed 1: 1",
            "1 completed the run: 1",
        ]
    );
    driven.release();
    drop(watched);
    rig.close(served).await;
}

/// A lease call whose answer is lost, or that meets `Unavailable`, is sent again unchanged:
/// the step's work runs once, and the body gets its output.
async fn sends_a_report_again_whose_answer_was_lost() {
    let rig = Rig::open().await;
    rig.put(function("pour")).await;
    let watched = rig.watched();
    *watched.faults.lock().expect("faults are not poisoned") = vec![
        ("begin_step", ErrorKind::Unavailable),
        ("complete_step", ErrorKind::Unknown),
        ("complete_run", ErrorKind::Unknown),
    ];
    let watched = Arc::new(watched);
    let (works, answers) = (Count::default(), Log::new());
    let (worked, answered) = (works.clone(), answers.clone());
    let executor =
        executor_on(Arc::clone(&watched), &rig).function("pour", "v1", move |mut execution| {
            let (worked, answered) = (worked.clone(), answered.clone());
            async move {
                let answer = execution
                    .step("pour", None, |_| async move {
                        worked.add();
                        Ok(br#""poured""#.to_vec())
                    })
                    .await;
                answered.push(answer.clone());
                answer
            }
        });
    let served = rig.serve(executor);
    let run_id = rig.start("pour").await;
    rig.until(&run_id, "completed").await;
    assert_eq!(works.get(), 1, "the step's work ran once");
    assert_eq!(
        answers.all(),
        [Ok(br#""poured""#.to_vec())],
        "the body got the step's output"
    );
    let seen = watched.seen.all();
    for fault in [
        "begin_step Unavailable",
        "complete_step Unknown",
        "complete_run Unknown",
    ] {
        assert!(seen.iter().any(|n| n == fault), "{fault} was met: {seen:?}");
    }
    // The run's report, sent again after a pause, arrives once the run reads completed.
    let patience = tokio::time::Instant::now() + PATIENCE;
    while watched
        .requests
        .all()
        .iter()
        .filter(|r| r.starts_with("complete_run: "))
        .count()
        < 2
        && tokio::time::Instant::now() < patience
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let requests = watched.requests.all();
    for method in ["begin_step", "complete_step", "complete_run"] {
        let sent: Vec<&String> = requests
            .iter()
            .filter(|r| r.starts_with(&format!("{method}: ")))
            .collect();
        assert!(
            sent.len() == 2 && sent[0] == sent[1],
            "{method} was sent twice, unchanged: {requests:?}"
        );
    }
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 pour",
            r#"1 completed 1: "poured""#,
            r#"1 completed the run: "poured""#,
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""poured""#.to_owned()))
    );
    drop(watched);
    rig.close(served).await;
}

/// A step's output the engine refuses as invalid, or over the limit, fails the attempt, which
/// is retried, as the work's own failure would be.
async fn fails_a_step_whose_output_is_refused() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        first_delay_seconds: Some(1),
        ..function("bake")
    })
    .await;
    let answers = Log::new();
    let answered = answers.clone();
    let executor = executor(&rig).function("bake", "v1", move |mut execution| {
        let answered = answered.clone();
        async move {
            let answer = execution
                .step("bake", None, |attempt| async move {
                    Ok(match attempt.number {
                        1 => b"{".to_vec(),
                        2 => vec![b' '; MAX_DATA_BYTES + 1],
                        _ => br#""baked""#.to_vec(),
                    })
                })
                .await;
            answered.push(answer.clone());
            answer
        }
    });
    let served = rig.serve(executor);
    let run_id = rig.start("bake").await;
    for attempts in [1, 2] {
        let answered = answers.wait(attempts).await;
        assert!(
            matches!(answered[attempts - 1], Err(Stop::Over(Over::Retry(_)))),
            "each refused output was answered with a retry: {answered:?}"
        );
        rig.until(&run_id, "retry_delay").await;
        // The delay grows from a second; three cover the second retry's.
        rig.clock.step(3_100);
    }
    rig.until(&run_id, "completed").await;
    assert!(
        matches!(answers.all()[..], [_, _, Ok(_)]),
        "the third attempt's output was the step's"
    );
    let journal = rig.journal(&run_id).await;
    assert_eq!(
        journal[..4],
        [
            "created",
            "claimed 1",
            "1 began 1 bake",
            "1 failed 1, attempt 1, retried: the engine refused the step's output: Invalid: step output is invalid: EOF while parsing an object at line 1 column 1"
        ],
        "the invalid output failed the attempt"
    );
    assert_eq!(
        journal[6],
        format!(
            "2 failed 1, attempt 2, retried: the step's output is {} bytes, over the limit of {MAX_DATA_BYTES}",
            MAX_DATA_BYTES + 1
        ),
        "the oversized output failed the attempt"
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""baked""#.to_owned()))
    );
    rig.close(served).await;
}

/// A step's work that outlasts its `timeout_at` is stopped there, on the engine's clock, and the
/// loop reports nothing: it renews the lease past the deadline until the engine's timeout, fired
/// later, ends the execution with `Conflict`, and the attempt fails with the engine's code (D194).
async fn stops_a_step_at_its_deadline() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        // Off the renewals' three-second beat, which also wakes the loop to read the clock.
        step_timeout_seconds: Some(31),
        // The retry is not due before the engine drains.
        first_delay_seconds: Some(60),
        ..function("simmer")
    })
    .await;
    let (watched, driven) = following(&rig).await;
    let watched = Arc::new(watched);
    let answers = Log::new();
    let (answered, seen) = (answers.clone(), watched.seen.clone());
    let origin = driven.origin;
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        // The engine's clock as the watched calls set it, read between them too.
        .clock(move || Timestamp::from_millis(START + millis(origin.elapsed())))
        .function("simmer", "v1", move |mut execution| {
            let (answered, seen) = (answered.clone(), seen.clone());
            async move {
                let answer = execution
                    .step("simmer", None, |_| async move {
                        let _noted = DropNote(seen);
                        std::future::pending().await
                    })
                    .await;
                answered.push(answer.clone());
                answer
            }
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("simmer").await;
    let served = rig.serve(executor);
    // The renewal at the deadline, answered: the engine has not fired the timeout.
    drive_to(&watched, &driven, "heartbeat 11's answer", |noted| {
        noted.starts_with("heartbeat 11: ")
    })
    .await;
    watched.follow_clock();
    assert_eq!(rig.hands().fire().await, 1, "the step's timeout fires");
    drive_to(&watched, &driven, "heartbeat 12's answer", |noted| {
        noted.starts_with("heartbeat 12: ")
    })
    .await;
    // Tokio rounds the step's begin, which the times are counted from, to its millisecond, or
    // not, as the clock stands: the deadline's timer falls on 31000 or 31001 after it.
    reported_nothing(&watched, |late| {
        vec![
            "heartbeat 10 at 30001".to_owned(),
            "heartbeat 10: lease to 40001".to_owned(),
            WORK_DROPPED.to_owned(),
            format!("heartbeat 11 at {}", 31_001 + late),
            format!("heartbeat 11: lease to {}", 41_001 + late),
            format!("heartbeat 12 at {}", 34_001 + late),
            format!("heartbeat 12: {:?}", Some(Err::<Timestamp, _>(timed_out()))),
        ]
    });
    driven.release();
    assert_eq!(
        answers.wait(1).await,
        [Err(Stop::Over(Over::Conflict(timed_out())))],
        "the renewal after the fire ended the execution"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 simmer with a deadline",
            "1 failed 1, attempt 1, retried: ironflowx.step_timed_out",
        ]
    );
    drop(watched);
    rig.close(served).await;
}

/// A renewal's `Conflict` that comes as a tick would give it up, every slot being taken, ends
/// the execution: answers are read before the oldest renewal is given up.
async fn stops_on_a_conflict_that_comes_as_a_renewal_is_given_up() {
    let rig = Rig::open().await;
    rig.put(function("guard")).await;
    let (mut watched, driven) = following(&rig).await;
    // The first reaches the engine once a rival holds the run, and is answered as the fourth is
    // due; the others never leave, so only the first can answer `Conflict`.
    watched.late = Some((
        1,
        Duration::from_millis(11_000),
        Duration::from_millis(12_000),
    ));
    watched.stalled = (2..=8).collect();
    let watched = Arc::new(watched);
    let answers = Log::new();
    let (watching, call, answered) = (
        Arc::clone(&watched),
        Arc::clone(&rig.scenario),
        answers.clone(),
    );
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("guard", "v1", move |mut execution| {
            let (watched, call, answered) =
                (Arc::clone(&watching), Arc::clone(&call), answered.clone());
            let noted = watched.seen.clone();
            async move {
                let answer = execution
                    .step("guard", None, |_| async move {
                        // Past the claim's lease, which no renewal moved.
                        tokio::time::sleep(Duration::from_millis(10_500)).await;
                        // Through the watched engine, so the clock waits for it.
                        let request = ClaimRunRequest {
                            functions: vec!["guard@v1".to_owned()],
                            lease_seconds: Some(10),
                            wait_seconds: Some(0),
                        };
                        let taken = watched.claim_run(&call, request).await;
                        let taken = taken.expect("the claim is answered").is_some();
                        watched.seen.push(format!("rival took the run: {taken}"));
                        tokio::time::sleep(Duration::from_millis(4_500)).await;
                        watched.seen.push("the work ran out".to_owned());
                        Ok(b"1".to_vec())
                    })
                    .await;
                answered.push(answer.clone());
                noted.push("answered".to_owned());
                answer
            }
        });
    // Due before the loop claims, so its first claim does not wait.
    rig.start("guard").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "answered").await;
    let seen = watched.seen.all();
    assert!(
        seen.contains(&"rival took the run: true".to_owned()),
        "the rival took the run: {seen:?}"
    );
    assert!(
        matches!(answers.all()[..], [Err(Stop::Over(Over::Conflict(_)))])
            && !seen.contains(&"the work ran out".to_owned()),
        "the renewal's Conflict stopped the work: {seen:?}"
    );
    driven.release();
    drop(watched);
    rig.close(served).await;
}

/// A report whose answer never comes, then is lost each time it is sent again, is given up
/// after about a lease's length: the run is handed back, with no attempt charged to the body,
/// and the loop ends on the last error.
async fn hands_back_a_run_whose_reports_go_unanswered() {
    let rig = Rig::open().await;
    rig.put(function("post")).await;
    let (mut watched, driven) = following(&rig).await;
    watched.unanswered = vec!["complete_step"];
    let watched = Arc::new(watched);
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("post", "v1", |mut execution| async move {
            execution
                .step("post", None, |_| async { Ok(b"1".to_vec()) })
                .await
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("post").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "release_run answered").await;
    let noted = renewals(&watched);
    let sent: Vec<&String> = noted
        .iter()
        .filter(|n| n.starts_with("complete_step at"))
        .collect();
    assert_eq!(
        sent.first().map(|n| n.as_str()),
        Some("complete_step at 0"),
        "{noted:?}"
    );
    // The first waits a third of the lease for its answer, then each lost one a pause; tokio
    // rounds each timer up to its next millisecond, or not, as the clock stands when it is set.
    let again: Option<i64> = sent
        .get(1)
        .and_then(|n| n.rsplit_once(' '))
        .and_then(|(_, at)| at.parse().ok());
    assert!(
        again.is_some_and(|at| (3_250..=3_252).contains(&at)),
        "the unanswered report was sent again: {noted:?}"
    );
    let times = |what: &str| -> Vec<i64> {
        noted
            .iter()
            .filter_map(|n| n.strip_prefix(what)?.parse().ok())
            .collect()
    };
    assert!(
        times("complete_step at ").iter().all(|at| *at < 9_000),
        "no report was sent past the budget: {noted:?}"
    );
    assert!(
        matches!(times("release_run at ")[..], [9_000..=9_002]),
        "the report was given up after about a lease's length: {noted:?}"
    );
    let made = watched
        .made
        .all()
        .iter()
        .filter(|m| *m == "complete_step")
        .count();
    let sent = watched
        .requests
        .all()
        .iter()
        .filter(|r| r.starts_with("complete_step: "))
        .count();
    assert_eq!(made, sent, "no call was made past the budget");
    let given_up = times("complete_step given up at ");
    let sends = times("complete_step at ");
    assert!(
        matches!((&given_up[..], &sends[..]), ([dropped], [_, again, ..]) if again - dropped >= 250),
        "the unanswered call was dropped before the pause: {noted:?}"
    );
    let ended = ended(served).await;
    assert_eq!(
        ended.kind,
        ErrorKind::Unknown,
        "the loop ended on the last error"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 post",
            "1 completed 1: 1",
            "released 1",
        ],
        "the run was handed back, with no attempt charged"
    );
    assert_eq!(rig.outcome(&run_id).await, (RunStatus::Queued, None));
    driven.release();
    drop(watched);
    rig.shut().await;
}

/// A step's deadline is on the engine's clock: while that clock stands, the work runs on past
/// the step's timeout on tokio's.
async fn keeps_working_while_the_engines_clock_stands() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        ..function("rest")
    })
    .await;
    let executor = executor(&rig).function("rest", "v1", |mut execution| async move {
        execution
            .step("rest", None, |_| async {
                tokio::time::sleep(Duration::from_millis(1_500)).await;
                Ok(br#""rested""#.to_vec())
            })
            .await
    });
    let served = rig.serve(executor);
    let run_id = rig.start("rest").await;
    rig.until(&run_id, "completed").await;
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 rest with a deadline",
            r#"1 completed 1: "rested""#,
            r#"1 completed the run: "rested""#,
        ],
        "the work ran past a second on tokio's clock"
    );
    rig.close(served).await;
}

/// A step whose deadline has passed on the engine's clock by the time `BeginStep` is answered
/// does not start its work, and the loop reports nothing: it renews the lease at once and on,
/// until the engine's timeout ends the execution, which fails the attempt (D194). On the driven
/// clock, where the timeout fires once the open plus the lease's length has passed.
async fn skips_the_work_of_a_step_whose_deadline_passed() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        // The retry is not due before the engine drains.
        first_delay_seconds: Some(60),
        ..function("late")
    })
    .await;
    let (watched, driven) = following(&rig).await;
    let watched = Arc::new(watched);
    let (works, answers) = (Count::default(), Log::new());
    let (worked, answered, seen) = (works.clone(), answers.clone(), watched.seen.clone());
    let origin = driven.origin;
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        // Two seconds on from the engine's, as when `BeginStep`'s answer was that long coming.
        .clock(move || Timestamp::from_millis(START + millis(origin.elapsed()) + 2_000))
        .function("late", "v1", move |mut execution| {
            let (worked, answered) = (worked.clone(), answered.clone());
            // Held by the work, which is dropped unstarted before the wait.
            let noted = DropNote(seen.clone());
            async move {
                let answer = execution
                    .step("late", None, move |_| {
                        let _noted = noted;
                        // Counted as the work is started, before its future is polled.
                        worked.add();
                        async { Ok(b"1".to_vec()) }
                    })
                    .await;
                answered.push(answer.clone());
                answer
            }
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("late").await;
    let served = rig.serve(executor);
    // The first renewal past where the engine fires, answered.
    drive_to(&watched, &driven, "heartbeat 5's answer", |noted| {
        noted.starts_with("heartbeat 5: ")
    })
    .await;
    watched.follow_clock();
    assert_eq!(rig.hands().fire().await, 1, "the step's timeout fires");
    drive_to(&watched, &driven, "heartbeat 6's answer", |noted| {
        noted.starts_with("heartbeat 6: ")
    })
    .await;
    reported_nothing(&watched, |_| {
        let mut noted = renewed_until_fired(0);
        noted.insert(1, WORK_DROPPED.to_owned());
        noted
    });
    driven.release();
    assert_eq!(
        answers.wait(1).await,
        [Err(Stop::Over(Over::Conflict(timed_out())))],
        "the renewal after the fire ended the execution"
    );
    assert_eq!(works.get(), 0, "the work never started");
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 late with a deadline",
            "1 failed 1, attempt 1, retried: ironflowx.step_timed_out",
        ]
    );
    drop(watched);
    rig.close(served).await;
}

/// What a loop past a step's deadline from its begin notes, on the driven clock with a lease
/// of 10 seconds: `n` renewals, at once and every 3 seconds, each renewed but the last, answered
/// `last` when it is set; `late` milliseconds on where tokio fired a timer a millisecond later.
fn renewed(n: u32, last: Option<OpError>, late: i64) -> Vec<String> {
    let mut noted = vec!["begin_step at 0".to_owned()];
    for (k, at) in (1..=n).zip((1 + late..).step_by(3_000)) {
        noted.push(format!("heartbeat {k} at {at}"));
        noted.push(match (&last, k == n) {
            (Some(error), true) => format!("heartbeat {k}: {:?}", Some(Err::<Timestamp, _>(error))),
            _ => format!("heartbeat {k}: lease to {}", at + 10_000),
        });
    }
    noted
}

/// What [`renewed`] notes when the fifth renewal is past the open plus the lease's length, after
/// which the test fires the timeout and the sixth meets it.
fn renewed_until_fired(late: i64) -> Vec<String> {
    renewed(6, Some(timed_out()), late)
}

/// Work that finishes once its deadline has passed on the engine's clock does not count: the
/// loop reads the clock as the work ends, reports nothing, and the engine's timeout fails the
/// attempt.
async fn stops_work_that_finishes_past_its_deadline() {
    deadline_passes_in_the_work("dash", false).await;
}

/// Work waiting when its deadline passes on the engine's clock is not resumed: the loop reads
/// the clock before each poll of the work.
async fn does_not_resume_work_past_its_deadline() {
    deadline_passes_in_the_work("nap", true).await;
}

/// A step's work that moves the loop's reading of the engine's clock past its deadline, with no
/// timeout fired, then, if `waits`, yields and notes that it resumed; and checks the work went no
/// further and the loop reported nothing until the engine fired the timeout. On the driven
/// clock, which stands still unless driven, so the loop's own wait between reads of the clock
/// cannot end first.
async fn deadline_passes_in_the_work(name: &'static str, waits: bool) {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        // The retry is not due before the engine drains.
        first_delay_seconds: Some(60),
        ..function(name)
    })
    .await;
    let (watched, driven) = following(&rig).await;
    let watched = Arc::new(watched);
    let (origin, ahead) = (driven.origin, Arc::new(AtomicI64::new(0)));
    let resumed = Log::new();
    let (moving, resuming, seen) = (Arc::clone(&ahead), resumed.clone(), watched.seen.clone());
    let executor = executor_on(Arc::clone(&watched), &rig)
        // The engine fires the timeout once the open plus the lease's length has passed.
        .lease_seconds(10)
        // The engine's clock as the watched calls set it, read between them too, and as far
        // ahead as the work moved it.
        .clock(move || {
            let ahead = ahead.load(Ordering::SeqCst);
            Timestamp::from_millis(START + millis(origin.elapsed()) + ahead)
        })
        .function(name, "v1", move |mut execution| {
            let (moving, resuming, seen) = (Arc::clone(&moving), resuming.clone(), seen.clone());
            async move {
                execution
                    .step(name, None, |_| async move {
                        let _noted = DropNote(seen);
                        moving.store(1_500, Ordering::SeqCst);
                        if waits {
                            tokio::task::yield_now().await;
                            resuming.push(());
                        }
                        Ok(b"1".to_vec())
                    })
                    .await
            }
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start(name).await;
    let served = rig.serve(executor);
    // The first renewal past where the engine fires, answered.
    drive_to(&watched, &driven, "heartbeat 5's answer", |noted| {
        noted.starts_with("heartbeat 5: ")
    })
    .await;
    watched.follow_clock();
    assert_eq!(rig.hands().fire().await, 1, "the step's timeout fires");
    drive_to(&watched, &driven, "heartbeat 6's answer", |noted| {
        noted.starts_with("heartbeat 6: ")
    })
    .await;
    // Only work that yields lets the loop read the clock a millisecond later.
    reported_nothing(&watched, |late| {
        let mut noted = renewed_until_fired(if waits { late } else { 0 });
        noted.insert(1, WORK_DROPPED.to_owned());
        noted
    });
    assert!(
        resumed.all().is_empty(),
        "the work did not go on past its deadline"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created".to_owned(),
            "claimed 1".to_owned(),
            format!("1 began 1 {name} with a deadline"),
            "1 failed 1, attempt 1, retried: ironflowx.step_timed_out".to_owned(),
        ],
        "the work's output past its deadline did not count"
    );
    driven.release();
    drop(watched);
    rig.close(served).await;
}

/// A renewal past a step's deadline refused for a reason other than `Conflict` ends the wait as a
/// refused report does: the loop reports the call's failure as the body's and goes on claiming.
async fn ends_the_wait_past_a_deadline_on_a_refused_renewal() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        ..function("tired")
    })
    .await;
    let mut watched = rig.watched();
    watched.refused = vec!["heartbeat"];
    let watched = Arc::new(watched);
    let answers = Log::new();
    let answered = answers.clone();
    let clock = rig.clock.clone();
    let executor = executor_on(Arc::clone(&watched), &rig)
        // Two seconds on from the engine's, as when `BeginStep`'s answer was that long coming.
        .clock(move || Timestamp::from_millis(clock.now().as_millis() + 2_000))
        .function("tired", "v1", move |mut execution| {
            let answered = answered.clone();
            async move {
                let answer = execution
                    .step("tired", None, |_| async { Ok(b"1".to_vec()) })
                    .await;
                answered.push(answer.clone());
                answer
            }
        });
    let served = rig.serve(executor);
    let run_id = rig.start("tired").await;
    assert_eq!(
        answers.wait(1).await,
        [Err(Stop::Error(watched::Watched::refusal()))],
        "the refused renewal ended the wait"
    );
    let renewals = watched.made.all();
    let renewals = renewals.iter().filter(|m| *m == "heartbeat").count();
    assert_eq!(renewals, 1, "the refusal was not left to the next renewal");
    rig.until(&run_id, "retry_delay").await;
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 tired with a deadline",
            "1 failed the body, attempt 1: a call failed: ResourceExhausted: the report is over \
             the message limit",
        ]
    );
    drop(watched);
    rig.close(served).await;
}

/// A drain ends the engine's timer driver, so a step past its deadline does not finish while the
/// engine drains: the loop renews on, and the app drops `serve`'s task. The engine, opened again,
/// fires the timeout before any claim, which fails the attempt; the loop reported nothing (D194).
async fn leaves_a_step_past_its_deadline_to_the_reopened_engine() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        ..function("stuck")
    })
    .await;
    let (watched, driven) = following(&rig).await;
    let watched = Arc::new(watched);
    let origin = driven.origin;
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        // Two seconds on from the engine's, as when `BeginStep`'s answer was that long coming.
        .clock(move || Timestamp::from_millis(START + millis(origin.elapsed()) + 2_000))
        .function("stuck", "v1", |mut execution| async move {
            execution
                .step("stuck", None, |_| async { Ok(b"1".to_vec()) })
                .await
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("stuck").await;
    let served = rig.serve(executor);
    drive_to(&watched, &driven, "heartbeat 1's answer", |noted| {
        noted.starts_with("heartbeat 1: ")
    })
    .await;
    rig.engine.begin_drain();
    // The first renewal past where the engine would fire, answered.
    drive_to(&watched, &driven, "heartbeat 5's answer", |noted| {
        noted.starts_with("heartbeat 5: ")
    })
    .await;
    watched.follow_clock();
    assert!(
        matches!(
            rig.engine.fire_due(FireLimit::MAX).await,
            Err(FireError::Draining)
        ),
        "a draining engine fires nothing"
    );
    drive_to(&watched, &driven, "heartbeat 6's answer", |noted| {
        noted.starts_with("heartbeat 6: ")
    })
    .await;
    reported_nothing(&watched, |_| renewed(6, None, 0));
    assert!(!served.is_finished(), "the loop renews on");
    served.abort();
    let _ = served.await;
    driven.release();
    drop(watched);
    let rig = rig.reopen().await;
    // Past the open plus the lease's length.
    rig.clock.step(11_000);
    assert_eq!(rig.hands().fire().await, 1, "the reopened engine fires");
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 stuck with a deadline",
            "1 failed 1, attempt 1, retried: ironflowx.step_timed_out",
        ]
    );
    rig.shut().await;
}

/// A renewal past a step's deadline whose answer was lost is sent again, as a lost report is: the
/// wait goes on, and the engine's timeout ends it (D194).
async fn resends_a_renewal_past_a_deadline_whose_answer_was_lost() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        // The retry is not due before the engine drains.
        first_delay_seconds: Some(60),
        ..function("lost")
    })
    .await;
    let (watched, driven) = following(&rig).await;
    watched
        .faults
        .lock()
        .expect("faults are not poisoned")
        .push(("heartbeat", ErrorKind::Unknown));
    let watched = Arc::new(watched);
    let origin = driven.origin;
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        // Two seconds on from the engine's, as when `BeginStep`'s answer was that long coming.
        .clock(move || Timestamp::from_millis(START + millis(origin.elapsed()) + 2_000))
        .function("lost", "v1", |mut execution| async move {
            execution
                .step("lost", None, |_| async { Ok(b"1".to_vec()) })
                .await
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("lost").await;
    let served = rig.serve(executor);
    drive_to(&watched, &driven, "heartbeat 6's answer", |noted| {
        noted.starts_with("heartbeat 6: ")
    })
    .await;
    watched.follow_clock();
    assert_eq!(rig.hands().fire().await, 1, "the step's timeout fires");
    drive_to(&watched, &driven, "heartbeat 7's answer", |noted| {
        noted.starts_with("heartbeat 7: ")
    })
    .await;
    let noted = renewals(&watched);
    // A pause after the lost answer; tokio rounds its timer up to its next millisecond, or not.
    let again: i64 = noted
        .iter()
        .find_map(|n| n.strip_prefix("heartbeat 2 at ")?.parse().ok())
        .expect("a second renewal");
    assert!(
        (251..=253).contains(&again),
        "the lost renewal was sent again after a pause: {noted:?}"
    );
    reported_nothing(&watched, |_| {
        let mut sent = vec![
            "begin_step at 0".to_owned(),
            "heartbeat Unknown".to_owned(),
            "heartbeat 1 at 1".to_owned(),
            "heartbeat 1: lease to 10001".to_owned(),
            format!("heartbeat 2 at {again}"),
            format!("heartbeat 2: lease to {}", again + 10_000),
        ];
        for (k, at) in (3..=7).zip((3_001..).step_by(3_000)) {
            sent.push(format!("heartbeat {k} at {at}"));
            sent.push(if k == 7 {
                format!("heartbeat 7: {:?}", Some(Err::<Timestamp, _>(timed_out())))
            } else {
                format!("heartbeat {k}: lease to {}", at + 10_000)
            });
        }
        sent
    });
    driven.release();
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 lost with a deadline",
            "1 failed 1, attempt 1, retried: ironflowx.step_timed_out",
        ]
    );
    drop(watched);
    rig.close(served).await;
}

/// A renewal past a step's deadline that waits longer than the beat for its answer, sent again,
/// moves the next one a beat on from its end, rather than sending the missed one at once (D194).
async fn paces_renewals_past_a_deadline_after_a_slow_one() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        // The retry is not due before the engine drains.
        first_delay_seconds: Some(60),
        ..function("slow")
    })
    .await;
    let (mut watched, driven) = following(&rig).await;
    // The first renewal is answered only after the loop has given it up, at a third of the lease.
    watched.late = Some((1, Duration::ZERO, Duration::from_millis(5_000)));
    let watched = Arc::new(watched);
    let origin = driven.origin;
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        // Two seconds on from the engine's, as when `BeginStep`'s answer was that long coming.
        .clock(move || Timestamp::from_millis(START + millis(origin.elapsed()) + 2_000))
        .function("slow", "v1", |mut execution| async move {
            execution
                .step("slow", None, |_| async { Ok(b"1".to_vec()) })
                .await
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("slow").await;
    let served = rig.serve(executor);
    drive_to(&watched, &driven, "heartbeat 5's answer", |noted| {
        noted.starts_with("heartbeat 5: ")
    })
    .await;
    let noted = renewals(&watched);
    let sent: Vec<i64> = noted
        .iter()
        .filter_map(|n| {
            n.strip_prefix("heartbeat ")?
                .split_once(" at ")?
                .1
                .parse()
                .ok()
        })
        .collect();
    // The first at once; the second once the first is given up, at a third of the lease, and a
    // pause; then each a beat on from the one before. Tokio rounds each timer up to its next
    // millisecond, or not, as the clock stands when it is set, so each step may be one more.
    let steps: Vec<i64> = sent.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(
        sent.len() == 5
            && (3_250..=3_253).contains(&steps[0])
            && steps[1..].iter().all(|step| (3_000..=3_001).contains(step)),
        "each renewal after the slow one came a beat on, none at once: {noted:?}"
    );
    watched.follow_clock();
    assert_eq!(rig.hands().fire().await, 1, "the step's timeout fires");
    drive_to(&watched, &driven, "heartbeat 6's answer", |noted| {
        noted.starts_with("heartbeat 6: ")
    })
    .await;
    let last = sent[4];
    reported_nothing(&watched, |late| {
        vec![
            format!("heartbeat 6 at {}", last + 3_000 + late),
            format!("heartbeat 6: {:?}", Some(Err::<Timestamp, _>(timed_out()))),
        ]
    });
    driven.release();
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 slow with a deadline",
            "1 failed 1, attempt 1, retried: ironflowx.step_timed_out",
        ]
    );
    drop(watched);
    rig.close(served).await;
}

/// Renewals past a step's deadline that go unanswered for about a lease's length end the wait as
/// an unanswered report does: the run is handed back, with no attempt charged, and the loop ends.
async fn hands_back_a_run_past_a_deadline_whose_renewals_go_unanswered() {
    let rig = Rig::open().await;
    rig.put(PutFunctionRequest {
        step_timeout_seconds: Some(1),
        ..function("mute")
    })
    .await;
    let (mut watched, driven) = following(&rig).await;
    watched.unanswered = vec!["heartbeat"];
    let watched = Arc::new(watched);
    let origin = driven.origin;
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        // Two seconds on from the engine's, as when `BeginStep`'s answer was that long coming.
        .clock(move || Timestamp::from_millis(START + millis(origin.elapsed()) + 2_000))
        .function("mute", "v1", |mut execution| async move {
            execution
                .step("mute", None, |_| async { Ok(b"1".to_vec()) })
                .await
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("mute").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "release_run answered").await;
    let noted = renewals(&watched);
    let times = |what: &str| -> Vec<i64> {
        noted
            .iter()
            .filter_map(|n| n.strip_prefix(what)?.parse().ok())
            .collect()
    };
    assert_eq!(times("heartbeat 1 at "), [1], "renewed at once: {noted:?}");
    assert!(
        noted[1..]
            .iter()
            .all(|n| n.starts_with("heartbeat ") || n.starts_with("release_run")),
        "only renewals were sent: {noted:?}"
    );
    let sent: Vec<i64> = noted
        .iter()
        .filter_map(|n| {
            n.strip_prefix("heartbeat ")?
                .split_once(" at ")?
                .1
                .parse()
                .ok()
        })
        .collect();
    assert!(
        sent.iter().all(|at| *at < 9_001),
        "no renewal was sent past the budget: {noted:?}"
    );
    assert!(
        matches!(times("release_run at ")[..], [9_001..=9_003]),
        "the renewals were given up after about a lease's length: {noted:?}"
    );
    driven.release();
    assert_eq!(ended(served).await.kind, ErrorKind::Unknown);
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 mute with a deadline",
            "released 1",
        ],
        "the run was handed back, with no attempt charged"
    );
    drop(watched);
    rig.shut().await;
}

/// A message the loop makes from a body's error is one the engine takes, however long the
/// error's, and with a NUL in it: the body's failure is retried, not ended by the report's
/// refusal.
async fn retries_a_body_whose_error_message_is_unreportable() {
    let rig = Rig::open().await;
    const PREFIX: &str = "a call failed: Unavailable: ";
    // Its two-byte character starts on the limit's last byte, so the cut falls before it.
    let fill = "x".repeat(MAX_ERROR_MESSAGE_BYTES - PREFIX.len() - 1);
    let runs = [
        (
            "long",
            format!("{fill}\u{e9}tail"),
            format!("{PREFIX}{fill}"),
        ),
        ("nul", "a\0b".to_owned(), format!("{PREFIX}a\u{fffd}b")),
    ];
    let mut executor = executor(&rig);
    for (name, message, _) in runs.clone() {
        rig.put(function(name)).await;
        executor = executor.function(name, "v1", move |_| {
            let message = message.clone();
            async move {
                Err(Stop::Error(OpError {
                    kind: ErrorKind::Unavailable,
                    message,
                    hint: None,
                    reason: None,
                }))
            }
        });
    }
    let served = rig.serve(executor);
    for (name, _, reported) in runs {
        let run_id = rig.start(name).await;
        rig.until(&run_id, "retry_delay").await;
        let journal = rig.journal(&run_id).await;
        assert!(
            journal[2] == format!("1 failed the body, attempt 1: {reported}"),
            "the {name} message was reported as made reportable: {:?}",
            journal[2].get(journal[2].len().saturating_sub(40)..)
        );
    }
    rig.close(served).await;
}

/// A body's own call that fails `Unavailable` is the body's failure, retried under the policy:
/// only a lease call left without an answer hands the run back and ends the loop.
async fn retries_a_body_whose_own_call_is_unavailable() {
    let rig = Rig::open().await;
    rig.put(function("fetch")).await;
    let executor = executor(&rig).function("fetch", "v1", |_| async {
        Err(Stop::Error(OpError {
            kind: ErrorKind::Unavailable,
            message: "the app's store is down".to_owned(),
            hint: None,
            reason: None,
        }))
    });
    let served = rig.serve(executor);
    let run_id = rig.start("fetch").await;
    rig.until(&run_id, "retry_delay").await;
    assert!(!served.is_finished(), "the loop went on serving");
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 failed the body, attempt 1: a call failed: Unavailable: the app's store is down",
        ],
        "the body's failure was charged, and the run not handed back"
    );
    rig.close(served).await;
}

/// A resend the loop decides on within its budget, but whose call is made only past it, is not
/// sent: the budget is read again as the call is first polled, and the loop ends on the lost
/// reply before it.
async fn sends_no_report_once_its_budget_is_spent() {
    let rig = Rig::open().await;
    rig.put(function("mail")).await;
    let mut watched = rig.watched();
    watched.unanswered = vec!["complete_step"];
    // The fourth: the first waits three seconds for its answer, the next two are lost, and the
    // fourth is decided on with more than five seconds of the nine left.
    watched.slow_to_make = Some(("complete_step", 4));
    let watched = Arc::new(watched);
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("mail", "v1", |mut execution| async move {
            execution
                .step("mail", None, |_| async { Ok(b"1".to_vec()) })
                .await
        });
    let run_id = rig.start("mail").await;
    let served = rig.serve(executor);
    let ended = ended(served).await;
    let made = watched
        .made
        .all()
        .iter()
        .filter(|m| *m == "complete_step")
        .count();
    assert_eq!(made, 4, "the slow call was the last made");
    let first = watched
        .made_first
        .lock()
        .expect("unpoisoned")
        .expect("a report was made");
    let arrivals: Vec<Duration> = watched
        .arrivals
        .all()
        .iter()
        .map(|at| at.duration_since(first))
        .collect();
    assert!(
        arrivals.len() == 3 && arrivals.iter().all(|at| *at < Duration::from_secs(9)),
        "the call made past the budget was never sent: {arrivals:?}"
    );
    assert_eq!(
        (ended.kind, ended.message.as_str()),
        (
            ErrorKind::Unknown,
            "complete_step's answer was lost, call 3"
        ),
        "the loop ended on the lost reply before it"
    );
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 mail",
            "1 completed 1: 1",
            "released 1",
        ]
    );
    drop(watched);
    rig.shut().await;
}

/// A last attempt the budget cuts short is given only what is left of it, and its error says
/// so: no answer within that time, not within a third of the lease.
async fn gives_a_last_attempt_only_the_budget_left() {
    let rig = Rig::open().await;
    rig.put(function("ship")).await;
    let (mut watched, driven) = following(&rig).await;
    watched.unanswered = vec!["complete_step"];
    watched.hung = vec!["complete_step"];
    let watched = Arc::new(watched);
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("ship", "v1", |mut execution| async move {
            execution
                .step("ship", None, |_| async { Ok(b"1".to_vec()) })
                .await
        });
    // Due before the loop claims, so its first claim does not wait.
    let run_id = rig.start("ship").await;
    let served = rig.serve(executor);
    drive(&watched, &driven, "release_run answered").await;
    let noted = renewals(&watched);
    let times = |what: &str| -> Vec<i64> {
        noted
            .iter()
            .filter_map(|n| n.strip_prefix(what)?.parse().ok())
            .collect()
    };
    let sends = times("complete_step at ");
    // Each waits three seconds, then a pause: the third is sent at about 6500, with 2500 left.
    assert!(
        matches!(sends[..], [0, _, _])
            && sends
                .windows(2)
                .all(|pair| (3_250..=3_252).contains(&(pair[1] - pair[0]))),
        "three reports were sent, each a wait and a pause after the last: {noted:?}"
    );
    // Each of the first two is given up a third of the lease after it was sent; the last, as the
    // budget is spent.
    let given_up = times("complete_step given up at ");
    assert!(
        matches!(given_up[..], [first, second, last]
            if (3_000..=3_001).contains(&(first - sends[0]))
                && (3_000..=3_001).contains(&(second - sends[1]))
                && (9_000..=9_001).contains(&last)),
        "each attempt was given up at its end, the last as the budget was spent: {noted:?}"
    );
    let ended = ended(served).await;
    let left = Duration::from_millis(u64::try_from(9_000 - sends[2]).expect("before the budget"));
    assert_eq!(
        (ended.kind, ended.message),
        (ErrorKind::Unknown, format!("no answer within {left:?}")),
        "the last attempt's error names the time it was given"
    );
    assert_eq!(rig.outcome(&run_id).await, (RunStatus::Queued, None));
    driven.release();
    drop(watched);
    rig.shut().await;
}

/// Calls `$then!` with every scenario, so the binary and its tests run one list.
macro_rules! each_scenario {
    ($then:ident) => {
        $then! {
            replays_recorded_steps_across_a_sleep,
            takes_a_run_started_while_its_claim_waits,
            retries_a_failed_step,
            reports_how_a_body_fails,
            hands_back_a_run_whose_report_is_refused,
            hands_back_a_run_whose_failure_report_is_refused,
            renews_the_lease_during_a_long_step,
            keeps_renewing_while_a_renewal_is_unanswered,
            keeps_renewing_while_renewals_are_slow,
            keeps_renewing_while_every_renewal_is_unanswered,
            sends_a_report_again_whose_answer_was_lost,
            fails_a_step_whose_output_is_refused,
            stops_a_step_at_its_deadline,
            stops_on_a_conflict_that_comes_as_a_renewal_is_given_up,
            hands_back_a_run_whose_reports_go_unanswered,
            keeps_working_while_the_engines_clock_stands,
            skips_the_work_of_a_step_whose_deadline_passed,
            stops_work_that_finishes_past_its_deadline,
            does_not_resume_work_past_its_deadline,
            ends_the_wait_past_a_deadline_on_a_refused_renewal,
            leaves_a_step_past_its_deadline_to_the_reopened_engine,
            resends_a_renewal_past_a_deadline_whose_answer_was_lost,
            hands_back_a_run_past_a_deadline_whose_renewals_go_unanswered,
            paces_renewals_past_a_deadline_after_a_slow_one,
            retries_a_body_whose_own_call_is_unavailable,
            retries_a_body_whose_error_message_is_unreportable,
            sends_no_report_once_its_budget_is_spent,
            gives_a_last_attempt_only_the_budget_left,
            stops_when_a_later_claim_takes_the_run,
            stops_when_a_step_times_out,
            forwards_pieces_only_while_it_holds_the_run,
            fails_a_sleep_answered_with_run,
            stops_when_the_run_has_ended,
            finishes_its_run_when_the_engine_drains,
        }
    };
}

/// The runtime a scenario runs on.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime")
}

fn main() {
    // Names given on the command line run those scenarios alone.
    let only: Vec<String> = std::env::args().skip(1).collect();
    macro_rules! chosen {
        ($($name:ident),* $(,)?) => {
            let names = [$(stringify!($name)),*];
            for name in &only {
                assert!(names.contains(&name.as_str()), "no scenario is named {name}");
            }
            let chosen = |name: &str| only.is_empty() || only.iter().any(|o| o == name);
            runtime().block_on(async {$(
                if chosen(stringify!($name)) {
                    $name().await;
                    println!("executor: {}", stringify!($name));
                }
            )*});
        };
    }
    each_scenario!(chosen);
}

#[cfg(test)]
mod tests {
    macro_rules! tests {
        ($($name:ident),* $(,)?) => {$(
            #[test]
            fn $name() {
                super::runtime().block_on(super::$name());
            }
        )*};
    }
    each_scenario!(tests);
}
