//! A reference executor loop for an app that runs its functions' code in its own process (#385,
//! D189). Copy this file: it is an example, not a library, and it uses only the `ironflowx`
//! facade and `tokio`. It is written against [`Operations`], so the same loop runs on an
//! in-process `Engine` with the app's own call, or on the proto client with a key that holds
//! `execute`.
//!
//! One [`Executor::serve`] holds one run at a time; an app that wants several at once runs
//! `serve` from several tasks. Each task sends only its own lease: every task of one app may share
//! one `embedder:<name>` call, and then only the execution number tells them apart.
//!
//! What the loop owns, so a body does not:
//!
//! - a waiting claim for the `name@code` pairs it serves;
//! - every `BeginStep` answer: run the work, replay a recorded output or failure, stop on an
//!   ended run or a sleep;
//! - renewing the lease every `renew_after_seconds` while a step's work runs, and stopping the
//!   work at the step's `timeout_at`, then reporting nothing and renewing until a `Conflict`,
//!   which the engine's timeout brings once something fires it (D194): an app that copies the
//!   loop runs `Engine::drive_timers` beside it, as `ironflowx-host`'s `serve` does, or calls
//!   `fire_due` itself;
//! - reporting each step and the run, sending a report again whose answer was lost, never came
//!   or met `Unavailable`: a step's output over the limit or refused as invalid fails the step;
//!   a run's, or a run report refused as invalid, fails the run; a report refused for another
//!   reason, or left without an answer for about a lease's length, hands the run back, with no
//!   attempt charged to the body, and ends the loop;
//! - stopping work on a run at the first `Conflict`: superseded, relabelled or timed out;
//! - ending when a claim is refused, which is how a drain shows, by the reason `engine_stopping`:
//!   the run in hand is finished first, since a drain ends only claims. A drain also ends the
//!   timer driver, so a step past its deadline does not finish while the engine drains: an app
//!   that drains drops `serve`'s task once it has waited as long as it will, and the engine
//!   fires the timeout after it opens again, unless a claim takes the run first, its lease
//!   lapsed, which counts a lost lease and no attempt of the step.
//!
//! A step's work that shows a reader pieces of its output checks [`Attempt::holds`] before it
//! forwards each piece or batch (D184).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ironflowx::core::{ErrorKind, Timestamp};
use ironflowx::proto::limits::{MAX_DATA_BYTES, MAX_ERROR_MESSAGE_BYTES};
use ironflowx::proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, FailRunRequest, FailStepRequest, FailStepResponse,
    GetRunRequest, HeartbeatRequest, HeartbeatResponse, OpError, Operations, ReleaseRunRequest,
    RunEnd, RunError, RunStatus,
};

/// The code `sleep` fails a step with when the engine answers a sleep with `run`: an engine
/// before 0.6 ignores the sleep fields, or the position was begun as work by another code label.
/// The wait must not pass as done (T14).
pub const SLEEP_UNSUPPORTED: &str = "sleep_unsupported";

/// How many renewals of one lease may wait for their answers at once: the engine asks for one
/// every third of the lease, so a lease's worth. At the limit, the oldest, out for a lease's
/// length, is given up for a new one.
const RENEWALS_IN_FLIGHT: usize = 3;

/// How long the loop waits before it sends a lease call again (see [`resend`]).
const RESEND_PAUSE: Duration = Duration::from_millis(250);

/// How often the loop reads the engine's clock while a step's work runs toward its deadline:
/// the deadline is on that clock, which tokio's does not follow when it is set.
const CLOCK_CHECK: Duration = Duration::from_secs(1);

/// Sends a lease call, then again, unchanged, while it is answered `Unknown`, its answer lost,
/// which a lease call may repeat without repeating work, or `Unavailable`, nothing having run,
/// or goes unanswered for a third of `for_at_most`, which counts as `Unknown`: for up to
/// `for_at_most`, about the lease's length, past which the run may be another claim's. Answers
/// the last answer.
async fn resend<T, Fut>(for_at_most: Duration, send: impl Fn() -> Fut) -> Result<T, OpError>
where
    Fut: Future<Output = Result<T, OpError>>,
{
    let until = tokio::time::Instant::now() + for_at_most;
    let wait = for_at_most / 3;
    let mut last: Option<OpError> = None;
    loop {
        let resent = last.is_some();
        // A resend is not made once the budget is spent, nor sent if it is spent by the time
        // the call, made, is first polled, however long the loop took to get there: the last
        // error is the answer.
        // One reading, for the check and the attempt's time alike.
        let started = tokio::time::Instant::now();
        if resent && started >= until {
            return Err(last.expect("a resend follows an error"));
        }
        let ends = (started + wait).min(until);
        // In a block, so a call given up is dropped before the pause, as a transport that
        // cancels on drop needs.
        let answer = {
            let mut call = std::pin::pin!(send());
            let mut first = true;
            let attempt = std::future::poll_fn(|cx| {
                if std::mem::take(&mut first) && resent && tokio::time::Instant::now() >= until {
                    return Poll::Ready(None);
                }
                call.as_mut().poll(cx).map(Some)
            });
            match tokio::time::timeout_at(ends, attempt).await {
                Ok(Some(answer)) => answer,
                Ok(None) => return Err(last.expect("a resend follows an error")),
                Err(_) => Err(OpError {
                    kind: ErrorKind::Unknown,
                    message: format!("no answer within {:?}", ends - started),
                    hint: None,
                    reason: None,
                }),
            }
        };
        match answer {
            Err(error) if matches!(error.kind, ErrorKind::Unknown | ErrorKind::Unavailable) => {
                let pause = (tokio::time::Instant::now() + RESEND_PAUSE).min(until);
                tokio::time::sleep_until(pause).await;
                last = Some(error);
            }
            answer => return answer,
        }
    }
}

/// A message the loop makes from text it did not write, such as an error's, made one the engine
/// takes: each NUL replaced, and cut to [`MAX_ERROR_MESSAGE_BYTES`] on a character's boundary.
/// Refused as invalid, it would end the run for good, whatever retries are left.
fn reportable(message: &str) -> String {
    let mut message = message.replace('\0', "\u{fffd}");
    if message.len() > MAX_ERROR_MESSAGE_BYTES {
        let mut end = MAX_ERROR_MESSAGE_BYTES;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    message
}

/// A step's lease call's answer, after [`resend`]: an error it gave up on is
/// [`Stop::Unanswered`], any other as [`Stop`]'s `From` has it.
fn lease_call<T>(answer: Result<T, OpError>) -> Result<T, Stop> {
    answer.map_err(|error| match error.kind {
        ErrorKind::Unknown | ErrorKind::Unavailable => Stop::Unanswered(error),
        _ => error.into(),
    })
}

/// The time an engine's own clock reads: the system's.
fn system_time() -> Timestamp {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp::from_millis(i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

/// A failure the app reports, of a step's work or of the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// At most `limits::MAX_ERROR_CODE_BYTES`, not starting with `ironflowx.`; `None`: none.
    pub code: Option<String>,
    /// At most `limits::MAX_ERROR_MESSAGE_BYTES`, and not empty.
    pub message: String,
    /// No retry, whatever attempts the policy leaves.
    pub final_failure: bool,
}

impl Failure {
    /// A failure the policy may retry.
    pub fn retryable(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            final_failure: false,
        }
    }

    /// A failure never retried.
    pub fn final_failure(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            final_failure: true,
        }
    }
}

/// Why this execution has nothing more to report. The loop claims again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Over {
    /// A call answered `Conflict`: a later claim took the run, a relabel or a step timeout ended
    /// this execution, or it was over already.
    Conflict(OpError),
    /// A sleep queued the run until then.
    Slept(Timestamp),
    /// A failure was retried: the run is queued until then.
    Retry(Timestamp),
    /// The run has ended, whoever ended it.
    Ended(RunEnd),
}

/// What stops a body. A body passes every [`Stop`] a step answers on with `?`, and may catch a
/// [`Stop::StepFailed`] to go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// A step's final failure, recorded: returned from the body, it ends the run with that error.
    StepFailed { position: u32, error: RunError },
    /// The body fails: reported as a body failure, retried under the policy.
    Failed(Failure),
    /// This execution is over.
    Over(Over),
    /// A call failed for another reason: reported as a body failure, so the run is retried.
    Error(OpError),
    /// A step's lease call went without an answer for about the lease's length: what the engine
    /// did is not known, and a `FailStep` may have charged the step's attempt. The loop asks to
    /// hand the run back with `ReleaseRun`, which may go unanswered too, charges the body no
    /// attempt, and ends.
    Unanswered(OpError),
}

impl From<OpError> for Stop {
    fn from(error: OpError) -> Self {
        if error.kind == ErrorKind::Conflict {
            Self::Over(Over::Conflict(error))
        } else {
            Self::Error(error)
        }
    }
}

type BodyFuture = Pin<Box<dyn Future<Output = Result<Vec<u8>, Stop>> + Send>>;
type Renewal<'a> = Pin<Box<dyn Future<Output = Result<HeartbeatResponse, OpError>> + Send + 'a>>;
type Body<O> = Box<dyn Fn(Execution<O>) -> BodyFuture + Send + Sync>;
type Now = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// Claims runs of the functions it serves and runs their bodies.
pub struct Executor<O> {
    ops: Arc<O>,
    call: Arc<Call>,
    lease_seconds: Option<u32>,
    wait_seconds: Option<u32>,
    now: Now,
    bodies: HashMap<String, Body<O>>,
}

impl<O: Operations + 'static> Executor<O> {
    /// An executor that calls `ops` as `call`, which must hold `execute`, and `read` for
    /// [`Attempt::holds`]. It serves nothing until [`Executor::function`] adds a body.
    pub fn new(ops: Arc<O>, call: Call) -> Self {
        Self {
            ops,
            call: Arc::new(call),
            lease_seconds: None,
            wait_seconds: None,
            now: Arc::new(system_time),
            bodies: HashMap::new(),
        }
    }

    /// The body that runs the code labelled `code` of the function `name`. The function itself is
    /// put apart: an executor only claims (D87).
    #[must_use]
    pub fn function<F, Fut>(mut self, name: &str, code: &str, body: F) -> Self
    where
        F: Fn(Execution<O>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<u8>, Stop>> + Send + 'static,
    {
        let body: Body<O> = Box::new(move |execution| Box::pin(body(execution)));
        self.bodies.insert(format!("{name}@{code}"), body);
        self
    }

    /// The lease each claim asks for, in seconds, within a claim's range; unset, the engine's
    /// default.
    #[must_use]
    pub fn lease_seconds(mut self, seconds: u32) -> Self {
        self.lease_seconds = Some(seconds);
        self
    }

    /// How long each claim waits for a due run, in seconds, within a claim's range; unset, the
    /// engine's default. A due time reached by a clock that was set, not by a commit, may be seen
    /// only at the next claim.
    #[must_use]
    pub fn wait_seconds(mut self, seconds: u32) -> Self {
        self.wait_seconds = Some(seconds);
        self
    }

    /// The time the engine's clock reads, which a step's `timeout_at` is on; unset, the system's,
    /// as an engine's own clock is. A test whose engine runs on a set clock passes its reading.
    #[must_use]
    pub fn clock(mut self, now: impl Fn() -> Timestamp + Send + Sync + 'static) -> Self {
        self.now = Arc::new(now);
        self
    }

    /// Claims and runs one run at a time until a claim is refused, and answers that refusal:
    /// `Unavailable` with the reason [`OpError::ENGINE_STOPPING`] once the engine drains, which an
    /// app reads as the end rather than a fault. A run in hand is finished before the next claim.
    /// It also ends, answering the refusal, when a run's report is refused for a reason other
    /// than `Conflict` or `Invalid`, or left without an answer for about a lease's length, as a
    /// step's renewals past its deadline may be too, after handing the run back: the next claim
    /// would likely meet the same refusal. Through the proto
    /// client a lost connection answers `Unavailable` too, and ends it: an app that wants to ride
    /// one out calls `serve` again.
    pub async fn serve(&self) -> OpError {
        let functions: Vec<String> = self.bodies.keys().cloned().collect();
        loop {
            let request = ClaimRunRequest {
                functions: functions.clone(),
                lease_seconds: self.lease_seconds,
                wait_seconds: self.wait_seconds,
            };
            match self.ops.claim_run(&self.call, request).await {
                Ok(Some(claim)) => {
                    if let Err(unfinished) = self.execute(claim).await {
                        return unfinished;
                    }
                }
                Ok(None) => {}
                Err(refused) => return refused,
            }
        }
    }

    /// Runs one claimed run's body and reports how it stopped. Answers a report's refusal other
    /// than `Conflict` or `Invalid`, or a lease call [`resend`] gave up on, once the run is
    /// handed back or that failed too.
    async fn execute(&self, claim: Claim) -> Result<(), OpError> {
        let body = &self.bodies[&format!("{}@{}", claim.function, claim.code)];
        let steps = Arc::new(AtomicU32::new(0));
        let lease = claim.lease.to_string();
        let renew_after = Duration::from_secs(claim.renew_after_seconds.into());
        let resend_for = renew_after * 3;
        let execution = Execution {
            ops: Arc::clone(&self.ops),
            call: Arc::clone(&self.call),
            lease: lease.clone(),
            renew_after,
            now: Arc::clone(&self.now),
            claim,
            steps: Arc::clone(&steps),
        };
        let stopped = body(execution).await;
        let call = &self.call;
        let reported = match stopped {
            // Sized before it is sent, as through the proto client a payload over the message
            // limit is refused before it leaves, as `ResourceExhausted`.
            Ok(output) if output.len() > MAX_DATA_BYTES => {
                let message = format!(
                    "the run's output is {} bytes, over the limit of {MAX_DATA_BYTES}",
                    output.len()
                );
                self.fail_body(resend_for, lease.clone(), Failure::final_failure(message))
                    .await
            }
            Ok(output) => {
                let request = CompleteRunRequest {
                    lease: lease.clone(),
                    steps: steps.load(Ordering::SeqCst),
                    output: Some(output),
                };
                let send = || self.ops.complete_run(call, request.clone());
                resend(resend_for, send).await.map(|_| ())
            }
            Err(Stop::StepFailed { position, .. }) => {
                let request = FailRunRequest {
                    lease: lease.clone(),
                    failed_step: Some(position),
                    ..FailRunRequest::default()
                };
                let send = || self.ops.fail_run(call, request.clone());
                resend(resend_for, send).await.map(|_| ())
            }
            Err(Stop::Failed(failure)) => self.fail_body(resend_for, lease.clone(), failure).await,
            // Not the body's failure: the run is handed back below, with no attempt charged.
            Err(Stop::Unanswered(error)) => Err(error),
            Err(Stop::Error(error)) => {
                let failure = Failure::retryable(reportable(&format!("a call failed: {error}")));
                self.fail_body(resend_for, lease.clone(), failure).await
            }
            Err(Stop::Over(_)) => Ok(()),
        };
        // `Conflict`: the run ended, or this execution is over; nothing is left to do.
        let refused = match reported {
            Err(error) if error.kind != ErrorKind::Conflict => error,
            _ => return Ok(()),
        };
        // The same body would make the same report: end the run with the refusal instead. If
        // that is refused too, its refusal is the one to answer.
        let mut refused = refused;
        if refused.kind == ErrorKind::Invalid {
            let message = reportable(&format!("the engine refused the run's report: {refused}"));
            match self
                .fail_body(resend_for, lease.clone(), Failure::final_failure(message))
                .await
            {
                Err(error) if error.kind != ErrorKind::Conflict => refused = error,
                _ => return Ok(()),
            }
        }
        // Hand the run back, so another claim takes it now, else it waits out the lease; either
        // way, stop claiming.
        let request = ReleaseRunRequest { lease };
        let _ = resend(resend_for, || self.ops.release_run(call, request.clone())).await;
        Err(refused)
    }

    async fn fail_body(
        &self,
        resend_for: Duration,
        lease: String,
        failure: Failure,
    ) -> Result<(), OpError> {
        let request = FailRunRequest {
            lease,
            failed_step: None,
            code: failure.code,
            message: Some(failure.message),
            final_failure: Some(failure.final_failure),
            retry_after_seconds: None,
        };
        let send = || self.ops.fail_run(&self.call, request.clone());
        resend(resend_for, send).await.map(|_| ())
    }
}

/// One execution of a claimed run, as its body sees it: the claim, and its steps in order.
pub struct Execution<O> {
    ops: Arc<O>,
    call: Arc<Call>,
    lease: String,
    renew_after: Duration,
    now: Now,
    claim: Claim,
    /// The positions this execution reached, which `CompleteRun` reports.
    steps: Arc<AtomicU32>,
}

impl<O: Operations + 'static> Execution<O> {
    /// What was claimed: the run's input or event, its function and code label, its lease.
    pub fn claim(&self) -> &Claim {
        &self.claim
    }

    /// The next step, named `name`. Its work runs only when the engine answers `run`, with the
    /// lease renewed while it does, and is stopped once the step's `timeout_at` has passed:
    /// it is not polled again, or not started, and a result it returns past it is discarded. A
    /// poll begun before the deadline runs as long as the work does not wait. The work is then
    /// dropped, and the loop reports nothing: the engine fails the attempt with
    /// `ironflowx.step_timed_out` when the timeout is fired, which may be a lease's length late,
    /// so the loop renews the lease until a renewal answers `Conflict` (D194). Only a call of
    /// `fire_due`, the timer driver's or the app's, fires it: see the module's notes on the
    /// driver and on a drain. A recorded output or failure is replayed without the work. An
    /// output over the limit, or one the engine refuses as invalid, fails the attempt. Answers
    /// the step's recorded output.
    ///
    /// # Errors
    ///
    /// [`Stop::StepFailed`] for the step's final failure, recorded now or before; any other
    /// [`Stop`] ends the execution, and the body passes it on: past the deadline, the
    /// renewal's `Conflict`, or the refusal that ended the wait.
    pub async fn step<W, Fut>(
        &mut self,
        name: &str,
        input: Option<Vec<u8>>,
        work: W,
    ) -> Result<Vec<u8>, Stop>
    where
        W: FnOnce(Attempt<O>) -> Fut,
        Fut: Future<Output = Result<Vec<u8>, Failure>> + Send,
    {
        let request = BeginStepRequest {
            name: name.to_owned(),
            input,
            ..BeginStepRequest::default()
        };
        let (position, attempt) = match self.begin(request).await? {
            Begun::Run { position, attempt } => (position, attempt),
            Begun::Recorded(recorded) => return recorded,
        };
        let deadline = attempt.timeout_at;
        // Passed while `BeginStep`'s answer was on its way: the work does not start.
        let worked = if deadline.is_some_and(|at| (self.now)() >= at) {
            drop(work);
            None
        } else {
            self.renewing(work(attempt), deadline).await?
        };
        // The work, if it started, is dropped by now.
        let Some(worked) = worked else {
            return Err(self.outlast().await);
        };
        let output = match worked {
            // Sized before it is sent, as the run's output is.
            Ok(output) if output.len() > MAX_DATA_BYTES => {
                let message = format!(
                    "the step's output is {} bytes, over the limit of {MAX_DATA_BYTES}",
                    output.len()
                );
                return self.fail_step(position, Failure::retryable(message)).await;
            }
            Ok(output) => output,
            Err(failure) => return self.fail_step(position, failure).await,
        };
        let request = CompleteStepRequest {
            lease: self.lease.clone(),
            position,
            output: Some(output),
        };
        let send = || self.ops.complete_step(&self.call, request.clone());
        match resend(self.resend_for(), send).await {
            Ok(CompleteStepResponse::Completed { output }) => Ok(output),
            Ok(CompleteStepResponse::Failed { error }) => Err(Stop::StepFailed { position, error }),
            // The work's output breaks a rule: the work's failure, as the protocol has it.
            Err(refused) if refused.kind == ErrorKind::Invalid => {
                let message =
                    reportable(&format!("the engine refused the step's output: {refused}"));
                self.fail_step(position, Failure::retryable(message)).await
            }
            Err(error) => lease_call(Err(error)),
        }
    }

    /// How long a lease call is sent again (see [`resend`]): about the lease's length.
    fn resend_for(&self) -> Duration {
        self.renew_after * 3
    }

    /// The next step, a sleep of `seconds`, within a sleep's range. The first time, the engine
    /// queues the run until the sleep is due and this execution is over; the execution that
    /// claims it then finds the sleep completed.
    ///
    /// # Errors
    ///
    /// [`Stop::Over`] with [`Over::Slept`] while the sleep is ahead; any other [`Stop`] as for
    /// [`Execution::step`].
    pub async fn sleep(&mut self, name: &str, seconds: u32) -> Result<(), Stop> {
        let request = BeginStepRequest {
            name: name.to_owned(),
            sleep_seconds: Some(seconds),
            ..BeginStepRequest::default()
        };
        match self.begin(request).await? {
            Begun::Recorded(recorded) => recorded.map(|_| ()),
            // The engine asks for work: it ignored the sleep, as an engine before 0.6 does, or the
            // position was begun as work by another code label. Fail the step for good, so the
            // run stops visibly instead of skipping its wait.
            Begun::Run { position, .. } => {
                let failure = Failure {
                    code: Some(SLEEP_UNSUPPORTED.to_owned()),
                    message: "the engine answered a sleep with run: it predates sleeps, or the \
                              position was begun as work"
                        .to_owned(),
                    final_failure: true,
                };
                self.fail_step(position, failure).await.map(|_| ())
            }
        }
    }

    /// Begins the next position and sorts the answer.
    async fn begin(&mut self, mut request: BeginStepRequest) -> Result<Begun<O>, Stop> {
        let position = self.steps.load(Ordering::SeqCst) + 1;
        request.lease.clone_from(&self.lease);
        request.position = position;
        let send = || self.ops.begin_step(&self.call, request.clone());
        let begun = match lease_call(resend(self.resend_for(), send).await)? {
            BeginStepResponse::Ended(end) => return Err(Stop::Over(Over::Ended(end))),
            BeginStepResponse::Sleeping { due_at } => return Err(Stop::Over(Over::Slept(due_at))),
            BeginStepResponse::Run {
                attempt,
                timeout_at,
            } => Begun::Run {
                position,
                attempt: Attempt {
                    number: attempt,
                    timeout_at,
                    ops: Arc::clone(&self.ops),
                    call: Arc::clone(&self.call),
                    run_id: self.claim.lease.run.to_string(),
                    execution: self.claim.lease.execution,
                },
            },
            BeginStepResponse::Completed { output } => Begun::Recorded(Ok(output)),
            BeginStepResponse::Failed { error } => {
                Begun::Recorded(Err(Stop::StepFailed { position, error }))
            }
        };
        self.steps.store(position, Ordering::SeqCst);
        Ok(begun)
    }

    /// Past a step's deadline, with the work dropped: reports nothing, and renews the lease at
    /// once and then every `renew_after`, or a `renew_after` after a renewal that took longer,
    /// rather than at once, its lease being new, until the engine's timeout, or any other end of the
    /// execution, makes a renewal answer `Conflict` (D194). Each renewal is a lease call like
    /// any other, sent again while its answer is lost ([`resend`]): one refused for another
    /// reason ends the wait, and the body's failure is reported, since no report follows to meet
    /// the refusal; one left without an answer for about the lease's length hands the run back
    /// and ends the loop. Answers how the wait ended.
    async fn outlast(&self) -> Stop {
        let mut next = tokio::time::Instant::now();
        let request = HeartbeatRequest {
            leases: vec![self.lease.clone()],
        };
        loop {
            tokio::time::sleep_until(next).await;
            let send = || {
                let request = request.clone();
                async move {
                    let mut answer = self.ops.heartbeat(&self.call, request).await?;
                    // One result, for the one lease named.
                    answer
                        .results
                        .pop()
                        .map_or(Ok(()), |renewed| renewed.map(|_| ()))
                }
            };
            if let Err(stop) = lease_call(resend(self.resend_for(), send).await) {
                return stop;
            }
            next += self.renew_after;
            let now = tokio::time::Instant::now();
            if next <= now {
                next = now + self.renew_after;
            }
        }
    }

    /// Runs `work`, renewing the lease every `renew_after`, until it is done, or the engine's
    /// clock reaches `deadline` (`None`), read every [`CLOCK_CHECK`] at most. The renewals run
    /// beside the work, so a renewal still waiting for its answer does not hold back work that is
    /// done, nor the next renewal: each is sent on time, and a slow one is not given up until
    /// [`RENEWALS_IN_FLIGHT`] are out. A renewal refused `Conflict`
    /// drops the work: the execution is over, and nothing it reports would count. Any other
    /// refusal, such as a lost connection through the proto client, leaves the lease to the next
    /// renewal. Renewals still out when the work ends are dropped.
    async fn renewing<T>(
        &self,
        work: impl Future<Output = T>,
        deadline: Option<Timestamp>,
    ) -> Result<Option<T>, Stop> {
        let period = self.renew_after;
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        let mut out: Vec<Renewal<'_>> = Vec::new();
        // Each renewal sent on its tick, and every one out polled, until one answers `Conflict`.
        // Answers are read before a tick gives up the oldest renewal, so a `Conflict` it holds
        // is not dropped with it.
        let renewals = std::future::poll_fn(|cx| {
            loop {
                let mut i = 0;
                while i < out.len() {
                    let Poll::Ready(answered) = out[i].as_mut().poll(cx) else {
                        i += 1;
                        continue;
                    };
                    drop(out.remove(i));
                    let refused = match answered {
                        Ok(mut answer) => answer.results.pop().and_then(Result::err),
                        Err(error) => Some(error),
                    };
                    if let Some(over) = refused.filter(|e| e.kind == ErrorKind::Conflict) {
                        return Poll::Ready(over);
                    }
                }
                if ticks.poll_tick(cx).is_pending() {
                    return Poll::Pending;
                }
                if out.len() == RENEWALS_IN_FLIGHT {
                    drop(out.remove(0));
                }
                let request = HeartbeatRequest {
                    leases: vec![self.lease.clone()],
                };
                out.push(Box::pin(self.ops.heartbeat(&self.call, request)));
            }
        });
        let reached = async {
            let Some(at) = deadline else {
                return std::future::pending().await;
            };
            loop {
                let now = (self.now)();
                if now >= at {
                    return;
                }
                let left = Duration::from_millis(at.as_millis().abs_diff(now.as_millis()));
                tokio::time::sleep(left.min(CLOCK_CHECK)).await;
            }
        };
        let past = || deadline.is_some_and(|at| (self.now)() >= at);
        // The clock is read before each poll of the work and once it is done: a poll that starts
        // past the deadline does not happen, and output from one that ends past it does not
        // count. A poll begun before it runs until the work waits, which a future that is
        // already ready does not make it do; `reached` wakes work that waits.
        let mut work = std::pin::pin!(work);
        let timed = std::future::poll_fn(|cx| {
            if past() {
                return Poll::Ready(None);
            }
            let done = std::task::ready!(work.as_mut().poll(cx));
            Poll::Ready(if past() { None } else { Some(done) })
        });
        // In this order when more than one is ready: a `Conflict` ends the execution, and a
        // deadline reached stops the work even if it is done.
        tokio::select! {
            biased;
            over = renewals => Err(Stop::Over(Over::Conflict(over))),
            () = reached => Ok(None),
            done = timed => Ok(done),
        }
    }

    async fn fail_step(&self, position: u32, failure: Failure) -> Result<Vec<u8>, Stop> {
        let request = FailStepRequest {
            lease: self.lease.clone(),
            position,
            code: failure.code,
            message: failure.message,
            final_failure: failure.final_failure,
            retry_after_seconds: None,
        };
        let send = || self.ops.fail_step(&self.call, request.clone());
        match lease_call(resend(self.resend_for(), send).await)? {
            FailStepResponse::Retry { due_at } => Err(Stop::Over(Over::Retry(due_at))),
            FailStepResponse::Failed { error } => Err(Stop::StepFailed { position, error }),
            FailStepResponse::Completed { output } => Ok(output),
        }
    }
}

/// What a begin left to do.
enum Begun<O> {
    /// Do the work.
    Run { position: u32, attempt: Attempt<O> },
    /// The step's recorded outcome, replayed.
    Recorded(Result<Vec<u8>, Stop>),
}

/// One attempt at a step's work, as the work sees it.
pub struct Attempt<O> {
    /// From 1: one plus the failures recorded for the step.
    pub number: u32,
    /// The step's deadline, when a timeout applies, on the engine's clock: past it, the loop
    /// polls the work no more and discards a result it returns (see [`Execution::step`]).
    pub timeout_at: Option<Timestamp>,
    ops: Arc<O>,
    call: Arc<Call>,
    run_id: String,
    execution: u32,
}

impl<O: Operations> Attempt<O> {
    /// Whether this execution still holds the run: `running`, at its own execution. Read before
    /// forwarding each piece of partial output, or each batch; forward only while it is true
    /// (D184). A read: it appends nothing and needs `read`.
    ///
    /// # Errors
    ///
    /// The read's own refusal.
    pub async fn holds(&self) -> Result<bool, OpError> {
        // Read as it is now, not waited on.
        let request = GetRunRequest {
            run_id: self.run_id.clone(),
            ..GetRunRequest::default()
        };
        let run = self.ops.get_run(&self.call, request).await?;
        Ok(run.status == RunStatus::Running && run.execution == self.execution)
    }
}
