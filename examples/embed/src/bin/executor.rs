//! Runs `embed::executor`'s loop in process, on an engine with a manual clock, and makes each case
//! it handles happen: a waiting claim, every `BeginStep` answer, renewals during a long step and
//! one left unanswered, a retried step, a refused report, `Conflict` from a later claim, a relabel
//! and a step timeout, the fence check before forwarding a piece, a sleep answered with `run`, and
//! a drain. Each case asserts what the body was answered, the run's journal and how the run
//! stands, and panics when one differs (#385). `tests/executor.rs` runs each as a test, for
//! `ci/stable.sh`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use embed::executor::{Executor, Failure, Over, SLEEP_UNSUPPORTED, Stop};
use ironflowx::cell::{ManualClock, new_env_ref};
use ironflowx::core::limits::MAX_DATA_BYTES;
use ironflowx::core::{ErrorKind, Timestamp};
use ironflowx::operations::{Engine, FireLimit};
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
        let clock = ManualClock::new(Timestamp::from_millis(START));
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
    fn watched(&self, hold_heartbeats: bool) -> Arc<watched::Watched> {
        Arc::new(watched::Watched {
            engine: Arc::clone(&self.engine),
            seen: Log::new(),
            hold_heartbeats,
        })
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

/// Checks the loop ended on a drain's refusal.
async fn drained(served: tokio::task::JoinHandle<OpError>) {
    let ended = tokio::time::timeout(PATIENCE, served).await;
    let refused = ended
        .expect("the loop did not stop after the drain")
        .expect("the loop does not panic");
    assert_eq!(
        refused,
        OpError {
            kind: ErrorKind::Unavailable,
            message: "the engine is stopping".to_owned(),
            hint: Some("claim again once the engine is back".to_owned()),
            reason: None,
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
    Executor::new(ops, call).wait_seconds(1)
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
    use std::sync::Arc;

    use ironflowx::core::Timestamp;
    use ironflowx::operations::Engine;
    use ironflowx::proto::*;

    use super::Log;

    /// Passes every call on to the engine, and notes each claim sent, with its wait, each claim
    /// answered and each heartbeat answered.
    pub(super) struct Watched {
        pub(super) engine: Arc<Engine>,
        pub(super) seen: Log<String>,
        /// The engine answers each heartbeat, and the answer never reaches the loop.
        pub(super) hold_heartbeats: bool,
    }

    impl Watched {
        fn sent(&self, request: &(dyn Any + Send + Sync)) {
            if let Some(claim) = request.downcast_ref::<ClaimRunRequest>() {
                let wait = claim.wait_seconds;
                self.seen.push(format!("claim, waiting {wait:?}"));
            }
        }

        async fn answered(&self, answer: &(dyn Any + Send + Sync)) {
            if let Some(claimed) = answer.downcast_ref::<Result<Option<Claim>, OpError>>() {
                let what = match claimed {
                    Ok(Some(_)) => "claimed",
                    Ok(None) => "claimed none",
                    Err(_) => "claim refused",
                };
                self.seen.push(what.to_owned());
            }
            if answer.is::<Result<HeartbeatResponse, OpError>>() {
                self.seen.push("heartbeat answered".to_owned());
                if self.hold_heartbeats {
                    std::future::pending::<()>().await;
                }
            }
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
                        async move {
                            self.sent(&request);
                            let answer = self.engine.$method(call, request).await;
                            self.answered(&answer).await;
                            answer
                        }
                    }
                )*)*
            }
        };
    }

    for_each_operation!(watched);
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
    async fn run(&self, run_id: &str) -> Run {
        let request = GetRunRequest {
            run_id: run_id.to_owned(),
        };
        self.engine
            .get_run(&self.call, request)
            .await
            .expect("the run reads")
    }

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
    let (r, c, a) = (reserved.clone(), charged.clone(), answers.clone());
    let executor = executor(&rig).function("order", "v1", move |mut execution| {
        let (reserved, charged, answered) = (r.clone(), c.clone(), a.clone());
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
            execution.sleep("cool-off", 60).await?;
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
    let watched = rig.watched(false);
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
    for name in ["charge", "pick", "label", "export"] {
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
            // A JSON string one byte over the limit: `CompleteRun` is refused `Invalid`.
            Ok(format!(r#""{}""#, "a".repeat(MAX_DATA_BYTES - 1)).into_bytes())
        });
    let served = rig.serve(executor);
    let (charge, pick, label, export) = (
        rig.start("charge").await,
        rig.start("pick").await,
        rig.start("label").await,
        rig.start("export").await,
    );
    rig.until(&charge, "failed").await;
    rig.until(&pick, "failed").await;
    rig.until(&label, "retry_delay").await;
    rig.until(&export, "failed").await;
    assert_eq!(
        rig.journal(&charge).await,
        [
            "created",
            "claimed 1",
            "1 began 1 card",
            "1 failed 1, attempt 1, final: card declined",
            "1 failed the run: card declined",
        ]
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
    let refused = format!(
        "the engine refused the run's report: Invalid: run output exceeds {MAX_DATA_BYTES} bytes"
    );
    assert_eq!(
        rig.journal(&export).await,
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
            (RunStatus::Failed, Some(refused)),
        ]
    );
    rig.close(served).await;
}

/// The loop renews the lease while a long step's work runs, each time before the lease lapses.
/// The loop's timer runs on real time, so here the engine's clock follows real time while the
/// work waits for two renewals; the run completes in the execution that claimed it.
async fn renews_the_lease_during_a_long_step() {
    let rig = Rig::open().await;
    rig.put(function("long")).await;
    let (hands, leases) = (rig.hands(), Log::new());
    let held = leases.clone();
    let executor = executor(&rig)
        .lease_seconds(10)
        .function("long", "v1", move |mut execution| {
            let (hands, held) = (hands.clone(), held.clone());
            let run_id = execution.claim().lease.run.to_string();
            async move {
                execution
                    .step("long", None, |_| async move {
                        // The loop renews after a third of the lease's length, three seconds.
                        let begun = tokio::time::Instant::now();
                        let mut last = hands.run(&run_id).await.lease_until;
                        held.push(last);
                        while held.all().len() < 3 {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            let elapsed = i64::try_from(begun.elapsed().as_millis());
                            let elapsed = elapsed.expect("a scenario lasts minutes");
                            hands.clock.set(Timestamp::from_millis(START + elapsed));
                            let now = hands.run(&run_id).await.lease_until;
                            if now != last {
                                held.push(now);
                                last = now;
                            }
                        }
                        Ok(br#""done""#.to_vec())
                    })
                    .await
            }
        });
    let served = rig.serve(executor);
    let run_id = rig.start("long").await;
    rig.until(&run_id, "completed").await;
    let leases: Vec<i64> = leases
        .all()
        .into_iter()
        .map(|lease| lease.expect("a running run's lease").as_millis())
        .collect();
    assert_eq!(leases[0], START + 10_000, "the claim's lease");
    for pair in leases.windows(2) {
        // A renewal moves the lease to its time plus the lease's length.
        let renewed_at = pair[1] - 10_000;
        assert!(
            pair[0] - 10_000 < renewed_at && renewed_at <= pair[0],
            "each renewal came before the lease lapsed: {leases:?}"
        );
    }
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
    rig.close(served).await;
}

/// A renewal whose answer never comes does not hold back a step's work that is done: the engine
/// renewed the lease, and the loop reports the step and the run while the answer is still out.
async fn finishes_a_step_while_a_renewal_is_unanswered() {
    let rig = Rig::open().await;
    rig.put(function("hold")).await;
    let watched = rig.watched(true);
    let seen = watched.seen.clone();
    let executor = executor_on(Arc::clone(&watched), &rig)
        .lease_seconds(10)
        .function("hold", "v1", move |mut execution| {
            let seen = seen.clone();
            async move {
                execution
                    .step("hold", None, |_| async move {
                        // The loop renews after three seconds; its answer is held back.
                        while !seen.all().iter().any(|s| s == "heartbeat answered") {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        Ok(br#""held""#.to_vec())
                    })
                    .await
            }
        });
    drop(watched);
    let served = rig.serve(executor);
    let run_id = rig.start("hold").await;
    rig.until(&run_id, "completed").await;
    assert_eq!(
        rig.journal(&run_id).await,
        [
            "created",
            "claimed 1",
            "1 began 1 hold",
            r#"1 completed 1: "held""#,
            r#"1 completed the run: "held""#,
        ]
    );
    assert_eq!(
        rig.outcome(&run_id).await,
        (RunStatus::Completed, Some(r#""held""#.to_owned()))
    );
    rig.close(served).await;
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
    let executor = executor(&rig).function("roast", "v1", move |mut execution| {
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

/// Calls `$then!` with every scenario, so the binary and its tests run one list.
macro_rules! each_scenario {
    ($then:ident) => {
        $then! {
            replays_recorded_steps_across_a_sleep,
            takes_a_run_started_while_its_claim_waits,
            retries_a_failed_step,
            reports_how_a_body_fails,
            renews_the_lease_during_a_long_step,
            finishes_a_step_while_a_renewal_is_unanswered,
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
