//! `timeouts.feature`, on the scenario's `Runs`, function "charge". "The operator" and "the
//! builder" are the builder's key. Under either adapter the clock is the scenario's `ManualClock`,
//! and "the engine fires its timers" calls `fire_due` on the engine the test holds; but TMR-038,
//! through the door alone, serves a fresh engine on the machine's clock with `ironflowx-host`,
//! whose timer driver fires it. An execution claims with a 30 second lease unless the scenario
//! names one, so a 30 second step timeout is its own effective deadline; "its step timed out" moves
//! the clock to that deadline and fires.

use std::time::Duration;

use cucumber::{given, then, when};
use ironflowx_core::{Clock, Emitter, ErrorKind, Timestamp};
use ironflowx_operations::{FireLimit, Fired};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, CompleteRunRequest, CompleteStepRequest, FailStepRequest,
    ForkRunRequest, GetRunJournalRequest, GetRunRequest, HeartbeatRequest, JournalKind,
    ListEventsRequest, OpError, Operations, PutFunctionRequest, RelabelRunRequest, RunStatus,
    StepRef,
};

use super::{Adapter, Runs, scopes};

const TIMED_OUT: &str = "ironflowx.run_timed_out";
const STEP_TIMED_OUT: &str = "ironflowx.step_timed_out";
/// The lease an execution of `timeouts.feature` claims with, unless the scenario names one.
const LEASE: u32 = 30;
const TIMED_OUT_EXECUTION: &str = "this execution timed out";

/// What this file's steps keep between them.
#[derive(Default)]
pub struct State {
    /// When the last begin was sent, and the deadline it answered.
    began: Option<Timestamp>,
    timeout_at: Option<Timestamp>,
    /// The run timeout the scenario put, and when each run it started was started, in order.
    run_timeout_seconds: Option<u32>,
    started_at: Vec<Timestamp>,
    /// What the last fire answered.
    fired: Option<Fired>,
    /// What a later execution's begin answered.
    begun: Option<BeginStepResponse>,
    /// A run's deadline as a step read it, for a later step to compare.
    kept: Option<Timestamp>,
    /// The fork the operator made, and when.
    fork: Option<(String, Timestamp)>,
    /// The engine is served with a host clock and its driver: the machine's clock, not the
    /// scenario's, ends a run.
    host_clock: bool,
}

impl State {
    /// A begin sent `at` answered run with `timeout_at`.
    pub(super) fn began(&mut self, at: Timestamp, timeout_at: Option<Timestamp>) {
        (self.began, self.timeout_at) = (Some(at), timeout_at);
    }
}

impl Runs {
    /// The executor claims the scenario's run with a lease of `seconds`: its lease.
    async fn claim_leased(&mut self, seconds: u32) {
        let executor = self.executor();
        let claim = self.claim_for(&executor, &["charge@v1"], Some(seconds));
        let claim = claim.await.unwrap().expect("a due run");
        assert_eq!(Some(claim.lease.run.to_string()), self.run_id);
        self.lease = Some(claim.lease.to_string());
    }

    /// The executor begins step 1 "pay", `once` or not, with `timeout_seconds`: what the engine
    /// answered, its time and deadline kept.
    async fn begin_timed(&mut self, once: bool, timeout_seconds: Option<u32>) -> BeginStepResponse {
        let req = BeginStepRequest {
            lease: self.lease(),
            position: 1,
            name: "pay".into(),
            once,
            timeout_seconds,
            ..BeginStepRequest::default()
        };
        let at = self.clock.now();
        let begun = self.ops().begin_step(&self.executor(), req).await.unwrap();
        let BeginStepResponse::Run {
            attempt: 1,
            timeout_at,
        } = begun
        else {
            panic!("run: {begun:?}");
        };
        self.timeouts.began(at, timeout_at);
        begun
    }

    /// A run of "charge", claimed with a lease of `lease` seconds, whose step 1 "pay" began.
    async fn began_pay(&mut self, lease: u32) {
        self.start().await;
        self.claim_leased(lease).await;
        self.begin_timed(false, None).await;
    }

    /// Moves the clock a millisecond past the begin's deadline, the effective one with a lease no
    /// longer than the timeout, begun after the open, and fires: the attempt fails with
    /// `ironflowx.step_timed_out` and the run is queued, retried while attempts remain, or due now
    /// with the failure recorded for a final timeout (a `once` step, or one on its last attempt);
    /// a deadline the lease still protects would leave the run running.
    async fn times_out(&mut self) {
        let deadline = self.timeouts.timeout_at.expect("a deadline");
        self.clock
            .step(deadline.as_millis() + 1 - self.clock.now().as_millis());
        self.fire_timers().await;
        let run = self.run().await;
        let code = run.error.as_ref().and_then(|e| e.code.as_deref());
        assert_eq!(
            (run.status, code),
            (RunStatus::Queued, Some(STEP_TIMED_OUT))
        );
    }

    fn timed_out_conflict(e: &OpError) {
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Conflict, TIMED_OUT_EXECUTION),
            "{e:?}"
        );
    }

    async fn fire_timers(&mut self) {
        self.fire_with(FireLimit::MAX).await;
    }

    async fn fire_with(&mut self, limit: FireLimit) {
        let fired = self.ops().engine().fire_due(limit).await;
        self.timeouts.fired = Some(fired.expect("the engine fires"));
    }

    /// How each of `runs` reads: its status and its error's code.
    async fn statuses(&self, runs: &[String]) -> Vec<(RunStatus, Option<String>)> {
        let bootstrap = super::call(self.bootstrap.as_ref().expect("the bootstrap key"));
        let mut read = Vec::new();
        for run_id in runs {
            let req = GetRunRequest {
                run_id: run_id.clone(),
                ..GetRunRequest::default()
            };
            let run = self.ops().get_run(&bootstrap, req).await.unwrap();
            read.push((run.status, run.error.and_then(|e| e.code)));
        }
        read
    }

    async fn reads_timed_out(&mut self) {
        let run = self.run().await;
        let error = run.error.clone().expect("an error");
        assert_eq!(
            (run.status, error.code.as_deref(), error.step),
            (RunStatus::Failed, Some(TIMED_OUT), None)
        );
        // Its deadline is its creation's time plus the timeout the scenario put first.
        let deadline = self.first_deadline(&run);
        if self.timeouts.host_clock {
            // The served driver ended it by the machine's clock, which no step reads.
            assert_eq!(run.deadline, Some(deadline));
            return;
        }
        // The fire ended it at the clock's time, which no step moves after the fire.
        let now = self.clock.now();
        assert_eq!((run.deadline, run.ended_at), (Some(deadline), Some(now)));
        // Due at the deadline itself (TMR-030): the clock moved there, unless a sleep's begin
        // ticked it a second on the way.
        if self.sleep.began.is_none() {
            assert_eq!(now, deadline, "it failed at its deadline");
        }
    }

    /// The deadline the scenario's first put gives `run`: its creation's time plus that timeout.
    fn first_deadline(&self, run: &ironflowx_proto::Run) -> Timestamp {
        let timeout = i64::from(self.timeouts.run_timeout_seconds.expect("a run timeout"));
        Timestamp::from_millis(run.created_at.as_millis() + timeout * 1_000)
    }

    /// Puts `name` on "v1" with a run timeout of `seconds`.
    async fn put_timed(&mut self, name: &str, seconds: u32) {
        let req = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            run_timeout_seconds: Some(seconds),
            ..PutFunctionRequest::default()
        };
        self.put_def(req).await.unwrap();
    }

    /// Steps the clock to the run's deadline and fires: the run has timed out.
    async fn time_out(&mut self) {
        let deadline = self.run().await.deadline.expect("a deadline");
        self.clock
            .step(deadline.as_millis() - self.clock.now().as_millis());
        self.fire_timers().await;
        self.reads_timed_out().await;
    }

    /// Keeps the run's deadline, which its function's run timeout set.
    async fn keep_deadline(&mut self) {
        let run = self.run().await;
        assert_eq!(run.deadline, Some(self.first_deadline(&run)));
        self.timeouts.kept = run.deadline;
    }
}

/// TMR-038, through the door alone (`@door:http`): the Background's engine is closed, and a fresh
/// one on the machine's clock is served as a host serves it, with its timer driver; the
/// Background's keys are made again on it.
#[given("the engine is served with a host clock")]
async fn served_with_host_clock(w: &mut Runs) {
    w.ops.take().expect("the Background's engine").close().await;
    let (hosted, key) = Adapter::hosted(&w.dir.path().join("hosted")).await;
    (w.ops, w.bootstrap) = (Some(hosted), Some(key));
    w.builder = Some(w.create(scopes("read write")).await);
    w.executor = Some(w.create(scopes("execute")).await);
    w.timeouts.host_clock = true;
}

#[when(regex = r"^(\d+) seconds pass with no call$")]
async fn pass_with_no_call(_: &mut Runs, seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

#[given(regex = r#"^function "(charge|remind)" with code "v1", run_timeout_seconds (\d+)$"#)]
async fn timed(w: &mut Runs, name: String, seconds: u32) {
    w.lease_seconds = Some(LEASE);
    w.timeouts.run_timeout_seconds = Some(seconds);
    w.put_timed(&name, seconds).await;
}

#[given(
    regex = r#"^function "charge" with code "v1", run_timeout_seconds (\d+), and a run of it was started$"#
)]
async fn timed_and_started(w: &mut Runs, seconds: u32) {
    w.lease_seconds = Some(LEASE);
    w.timeouts.run_timeout_seconds = Some(seconds);
    w.put_timed("charge", seconds).await;
    w.start().await;
    w.keep_deadline().await;
}

#[given(regex = r#"^a run of "charge" timed out$"#)]
async fn timed_out(w: &mut Runs) {
    w.start().await;
    w.time_out().await;
}

#[given(regex = r#"^another run of "charge" was started$"#)]
async fn another_started(w: &mut Runs) {
    w.start().await;
    w.keep_deadline().await;
}

#[given(
    regex = r#"^an execution completed step 1 "reserve" and began step 2 "pay", and the run timed out$"#
)]
async fn began_pay_and_timed_out(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
    let begun = w.begin(&w.executor(), &w.lease(), 2, "pay").await;
    assert_eq!(
        begun,
        ironflowx_proto::BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    w.time_out().await;
}

/// TMR-035: the put takes, so the run timeout the run keeps is not the function's.
#[when(regex = r#"^the builder puts "charge" with run_timeout_seconds (\d+)$"#)]
async fn puts_another_timeout(w: &mut Runs, seconds: u32) {
    w.put_timed("charge", seconds).await;
    assert_eq!(w.get("charge").await.run_timeout_seconds, Some(seconds));
}

#[when(regex = r"^the operator forks it from step 1 after (\d+) seconds more$")]
async fn forks_later(w: &mut Runs, seconds: i64) {
    w.clock.step(seconds * 1_000);
    let operator = w.builder().await;
    let req = ForkRunRequest {
        run_id: w.run_id.clone().expect("a run"),
        from_step: 1,
        code: None,
        idempotency_key: None,
    };
    let fork = w.ops().fork_run(&operator, req).await.unwrap();
    assert!(!fork.duplicate);
    w.timeouts.fork = Some((fork.run_id.to_string(), w.clock.now()));
}

#[when(regex = r#"^the operator relabels it to "(\w+)" (\d+) seconds later$"#)]
async fn relabels_later(w: &mut Runs, code: String, seconds: i64) {
    w.clock.step(seconds * 1_000);
    let operator = w.builder().await;
    let req = RelabelRunRequest {
        run_id: w.run_id.clone().expect("a run"),
        code: code.clone(),
        if_unheld: false,
    };
    let relabelled = w.ops().relabel_run(&operator, req).await.unwrap();
    assert_eq!((relabelled.changed, relabelled.run.code), (true, code));
}

#[when(
    regex = r"^the clock moves (\d+) seconds and the operator asks for an explanation before the engine fires its timers$"
)]
async fn moves_and_asks(w: &mut Runs, seconds: i64) {
    w.clock.step(seconds * 1_000);
    let run_id = w.run_id.clone().expect("a run");
    w.ask(run_id).await;
}

#[given(
    regex = r#"^function "charge" with code "v1", step_timeout_seconds (\d+|absent)(?: and max_attempts (\d+))?(?: and run_timeout_seconds (\d+))?$"#
)]
async fn step_timed(w: &mut Runs, seconds: String, attempts: String, run: String) {
    w.lease_seconds = Some(LEASE);
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        step_timeout_seconds: seconds.parse().ok(),
        max_attempts: attempts.parse().ok(),
        run_timeout_seconds: run.parse().ok(),
        ..PutFunctionRequest::default()
    };
    w.put_def(req).await.unwrap();
}

#[given(regex = r#"^an execution with a (\d+) second lease began step 1 "pay"$"#)]
async fn began_leased(w: &mut Runs, lease: u32) {
    w.began_pay(lease).await;
}

#[given(
    regex = r#"^an execution began step 1 "pay", and the engine answered run with timeout_at 30 seconds later$"#
)]
async fn began_answered(w: &mut Runs) {
    w.began_pay(LEASE).await;
    let began = w.timeouts.began.unwrap();
    let later = Timestamp::from_millis(began.as_millis() + 30_000);
    assert_eq!(w.timeouts.timeout_at, Some(later));
}

#[given(
    regex = r#"^an execution began step 1 "pay",? and its step timed out(?:, to be retried)?$"#
)]
async fn began_timed_out(w: &mut Runs) {
    w.began_pay(LEASE).await;
    w.times_out().await;
}

#[given(regex = r#"^an execution began step 1 "pay" as once, and its step timed out$"#)]
async fn began_once_timed_out(w: &mut Runs) {
    w.start().await;
    w.claim_leased(LEASE).await;
    w.begin_timed(true, None).await;
    w.times_out().await;
}

#[given(regex = r#"^an execution began step 1 "pay" and released the run$"#)]
async fn began_released(w: &mut Runs) {
    w.began_pay(LEASE).await;
    w.release(&w.executor(), &w.lease()).await.unwrap();
}

#[given(
    regex = r#"^an execution began step 1 "pay" of a run of "charge" as soon as it was started$"#
)]
async fn began_at_start(w: &mut Runs) {
    w.began_pay(LEASE).await;
    // TMR-034's premise: the run's deadline, the step's and the lease all end 30 s after the
    // begin, so the step's effective deadline is its stored one and both are due together.
    let run = w.run().await;
    let at = w
        .timeouts
        .began
        .map(|t| Timestamp::from_millis(t.as_millis() + 30_000));
    assert!(at.is_some(), "a begin");
    // The step's deadline as answered and as stored, which fire reads.
    let four = (
        run.deadline,
        w.timeouts.timeout_at,
        run.step_deadline,
        run.lease_until,
    );
    assert_eq!(
        four,
        (at, at, at, at),
        "run deadline, step deadline answered and stored, lease: {run:?}"
    );
}

#[when(regex = r#"^an execution begins step 1 "pay" with timeout_seconds (\d+|absent)$"#)]
async fn begins_with(w: &mut Runs, seconds: String) {
    w.start().await;
    w.claim_leased(LEASE).await;
    w.begin_timed(false, seconds.parse().ok()).await;
}

#[when(
    regex = r"^the clock moves 31 seconds and the execution completes step 1 before the engine fires its timers$"
)]
async fn completes_before_fire(w: &mut Runs) {
    w.clock.step(31_000);
    let answer = w.completes_pay().await.unwrap();
    let completed = ironflowx_proto::CompleteStepResponse::Completed {
        output: b"1".to_vec(),
    };
    assert_eq!(answer, completed, "the report taken, not a failure");
}

#[when("the execution completes step 1")]
async fn completes_late(w: &mut Runs) {
    w.outcome = Some(w.completes_pay().await.map(drop));
}

#[when(regex = r#"^the execution fails step 1 "pay" with code "declined", to be retried$"#)]
async fn fails_late(w: &mut Runs) {
    let req = FailStepRequest {
        lease: w.lease(),
        position: 1,
        code: Some("declined".into()),
        message: "declined".into(),
        final_failure: false,
        retry_after_seconds: None,
    };
    w.report_step(req).await;
}

#[when(
    regex = r"^the engine is closed, the clock moves (\d+) seconds, and the engine is reopened$"
)]
async fn reopened_later(w: &mut Runs, seconds: i64) {
    assert!(!w.remote, "a reopen is @local");
    w.ops.take().expect("an engine").close().await;
    w.clock.step(seconds * 1_000);
    super::open_again(w).await;
}

#[when("the engine fires its timers")]
async fn fires(w: &mut Runs) {
    w.keep_seen().await;
    w.fire_timers().await;
}

#[then(
    regex = r#"^the run reads queued in a retry delay, with error code "ironflowx.step_timed_out" on step 1, attempt 1 of 3$"#
)]
async fn reads_retried(w: &mut Runs) {
    w.reads_retried(3).await;
}

#[then(regex = r#"^step 1's attempt fails with "ironflowx.step_timed_out"$"#)]
async fn attempt_failed(w: &mut Runs) {
    w.reads_retried(10).await;
}

#[then(
    regex = r#"^its last entry is step_failed, by embedder:engine, with "ironflowx.step_timed_out", attempt 1 and a due time$"#
)]
fn last_step_failed(w: &mut Runs) {
    let last = w.entries().last().expect("an entry");
    assert!(
        matches!(&last.kind, JournalKind::StepFailed { position: 1, error, attempt: 1, due_at: Some(_), .. }
            if error.code.as_deref() == Some(STEP_TIMED_OUT)),
        "{last:?}"
    );
    assert_eq!(last.by, "embedder:engine".parse::<Emitter>().unwrap());
}

#[then(regex = r#"^the execution's heartbeat is a conflict, "this execution timed out"$"#)]
async fn heartbeat_conflicts(w: &mut Runs) {
    let req = HeartbeatRequest {
        leases: vec![w.lease()],
    };
    let beat = w.ops().heartbeat(&w.executor(), req).await.unwrap();
    let [Err(e)] = beat.results.as_slice() else {
        panic!("one refusal: {beat:?}");
    };
    Runs::timed_out_conflict(e);
}

#[then("the step is completed")]
async fn step_completed(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.steps, run.step),
        (RunStatus::Running, 1, None)
    );
    // Its outcome is the output reported, and no failure of it is in the journal.
    let journal = w.read_journal().await;
    let step: Vec<_> = journal
        .entries
        .iter()
        .filter(|e| {
            matches!(
                &e.kind,
                JournalKind::StepCompleted { position: 1, .. }
                    | JournalKind::StepFailed { position: 1, .. }
            )
        })
        .collect();
    assert!(
        matches!(step.as_slice(), [e] if matches!(&e.kind,
            JournalKind::StepCompleted { output, .. } if output.as_slice() == b"1")),
        "TMR-022 the step's one outcome is the output reported: {journal:?}"
    );
}

#[then("the engine fires its timers and appends nothing")]
async fn fires_nothing(w: &mut Runs) {
    w.keep_seen().await;
    w.fire_timers().await;
    w.nothing_appended().await;
}

#[then(regex = r#"^the engine refuses it as a conflict, "this execution timed out"$"#)]
fn refused_timed_out(w: &mut Runs) {
    Runs::timed_out_conflict(w.refused(ErrorKind::Conflict));
}

#[then("step 1 has no outcome")]
async fn no_outcome(w: &mut Runs) {
    let journal = w.read_journal().await;
    // A retried failure, which has a due time, is no outcome; a final one would be.
    let outcomes = journal.entries.iter().filter(|e| {
        matches!(&e.kind, JournalKind::StepCompleted { position: 1, .. })
            || matches!(
                &e.kind,
                JournalKind::StepFailed {
                    position: 1,
                    due_at: None,
                    ..
                }
            )
    });
    assert_eq!(outcomes.count(), 0, "{journal:?}");
}

#[then("its release is a conflict too")]
async fn release_conflicts(w: &mut Runs) {
    let e = w.release(&w.executor(), &w.lease()).await.unwrap_err();
    Runs::timed_out_conflict(&e);
}

#[then("the run's journal ends with the engine's step_failed")]
async fn journal_ends_with_fire(w: &mut Runs) {
    w.read_journal().await;
    last_step_failed(w);
}

#[then(
    regex = r"^the engine answers run with timeout_at (\d+ seconds|no deadline) after the begin$"
)]
fn answered_timeout(w: &mut Runs, applied: String) {
    let began = w.timeouts.began.expect("a begin").as_millis();
    let seconds: Option<i64> = applied.strip_suffix(" seconds").map(|s| s.parse().unwrap());
    let expected = seconds.map(|s| Timestamp::from_millis(began + s * 1_000));
    assert_eq!(w.timeouts.timeout_at, expected);
}

#[then(
    regex = r#"^the run reads failed with "ironflowx.run_timed_out", and step 1 has no failure$"#
)]
async fn run_timeout_alone(w: &mut Runs) {
    let run = w.run().await;
    let error = run.error.expect("an error");
    assert_eq!(
        (run.status, error.code.as_deref(), error.step),
        (RunStatus::Failed, Some(TIMED_OUT), None)
    );
    let journal = w.read_journal().await;
    let failed = journal
        .entries
        .iter()
        .any(|e| matches!(e.kind, JournalKind::StepFailed { .. }));
    assert!(!failed, "{journal:?}");
}

#[then(
    regex = r#"^the reason is retry_delay, with step 1 "pay", attempt 1 of 3 and the error "ironflowx.step_timed_out"$"#
)]
async fn explained_retry(w: &mut Runs) {
    let due = w.run().await.due_at;
    let e = w.explained();
    let pay = Some(StepRef {
        position: 1,
        name: "pay".into(),
    });
    assert_eq!(
        (
            e.reason.as_str(),
            &e.step,
            e.attempt,
            e.max_attempts,
            e.due_at
        ),
        ("retry_delay", &pay, Some(1), Some(3), due)
    );
    let error = e.error.as_ref().expect("the error retried");
    assert_eq!(
        (error.code.as_deref(), &error.step),
        (Some(STEP_TIMED_OUT), &pay)
    );
}

#[given(regex = r#"^a run of "charge" was started and nobody claimed it$"#)]
async fn unclaimed(w: &mut Runs) {
    w.start().await;
}

#[given(regex = r#"^an execution began step 1 "pay" of a run of "charge"$"#)]
async fn held(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    let (cx, lease) = (w.executor(), w.lease());
    w.begin(&cx, &lease, 1, "pay").await;
}

#[when(regex = r"^the clock moves (\d+) (?:more )?seconds? and the engine fires its timers$")]
async fn moves_and_fires(w: &mut Runs, seconds: i64) {
    if w.run_id.is_some() {
        w.keep_seen().await;
    }
    w.clock.step(seconds * 1_000);
    // TMR-032: the run is still asleep when the fire comes, so its deadline, not its wake, ends it.
    if w.sleep.began.is_some() {
        let due = w.run().await.due_at;
        assert_eq!(
            due, w.sleep.due,
            "the run keeps the wake its begin answered"
        );
        assert!(
            due > Some(w.clock.now()),
            "the run still sleeps at the fire"
        );
    }
    w.fire_timers().await;
}

#[given(regex = r#"^(\d+) runs of "charge" were started, one a second$"#)]
async fn started_one_a_second(w: &mut Runs, count: usize) {
    for _ in 0..count {
        w.timeouts.started_at.push(w.clock.now());
        w.start().await;
        w.clock.step(1_000);
    }
}

/// TMR-033 keeps `read.db`: the engine opens on the store it closed with.
#[when("the engine is closed, the clock moves one day, and the engine is reopened")]
async fn reopened_a_day_later(w: &mut Runs) {
    super::reopen(w, 86_400_000).await;
}

#[when(regex = r"^the engine fires its timers with limit (\d+)$")]
async fn fires_with(w: &mut Runs, limit: u16) {
    w.fire_with(FireLimit::new(limit).expect("a limit FireLimit takes"))
        .await;
}

#[when("the engine fires its timers again")]
async fn fires_again(w: &mut Runs) {
    w.fire_with(FireLimit::MAX).await;
}

#[then(regex = r"^(\d+) runs fail, the (\d+) started first, and next_due is in the past$")]
async fn first_fail(w: &mut Runs, count: u32, first: usize) {
    let (started_first, rest) = w.started.split_at(first);
    let timed_out = (RunStatus::Failed, Some(TIMED_OUT.to_owned()));
    let read = w.statuses(started_first).await;
    assert!(
        read.iter().all(|s| *s == timed_out),
        "TMR-033 the first started: {read:?}"
    );
    let read = w.statuses(rest).await;
    assert!(
        read.iter().all(|s| *s == (RunStatus::Queued, None)),
        "TMR-033 the rest: {read:?}"
    );
    // The earliest left: the next started, its deadline from the fixture, a day past.
    let timeout = i64::from(w.timeouts.run_timeout_seconds.expect("a run timeout"));
    let next = w.timeouts.started_at[first].as_millis() + timeout * 1_000;
    let next = Timestamp::from_millis(next);
    let answer = Some(Fired {
        fired: count,
        next_due: Some(next),
    });
    assert_eq!(w.timeouts.fired, answer, "TMR-033 the first fire's answer");
}

#[then(regex = r"^the other (\d+) fail and next_due is none$")]
async fn others_fail(w: &mut Runs, count: u32) {
    let timed_out = (RunStatus::Failed, Some(TIMED_OUT.to_owned()));
    let others = w.started.len() - usize::try_from(count).unwrap();
    let read = w.statuses(&w.started[others..]).await;
    assert!(
        read.iter().all(|s| *s == timed_out),
        "TMR-033 the others: {read:?}"
    );
    let answer = Some(Fired {
        fired: count,
        next_due: None,
    });
    assert_eq!(w.timeouts.fired, answer, "TMR-033 the second fire's answer");
}

#[when(
    regex = r#"^the builder puts "charge" with code "v1" and (run_timeout_seconds|step_timeout_seconds) (\d+)$"#
)]
async fn puts_timeout(w: &mut Runs, field: String, seconds: u32) {
    let step = field == "step_timeout_seconds";
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: (!step).then_some(seconds),
        step_timeout_seconds: step.then_some(seconds),
        ..PutFunctionRequest::default()
    };
    w.outcome = Some(w.put_def(req).await.map(drop));
}

/// TMR-036: the fork's `GetRun` and its journal's `forked` entry carry one fresh deadline.
#[then(regex = r"^the fork's deadline is (\d+) seconds after the fork was made$")]
async fn fork_deadline(w: &mut Runs, seconds: i64) {
    let (fork, made) = w.timeouts.fork.clone().expect("a fork");
    let deadline = Some(Timestamp::from_millis(made.as_millis() + seconds * 1_000));
    let operator = w.builder().await;
    let req = GetRunRequest {
        run_id: fork.clone(),
        ..GetRunRequest::default()
    };
    let run = w.ops().get_run(&operator, req).await.unwrap();
    assert_eq!(
        (run.status, run.created_at, run.deadline),
        (RunStatus::Queued, made, deadline)
    );
    let req = GetRunJournalRequest {
        run_id: fork,
        ..GetRunJournalRequest::default()
    };
    let journal = w.ops().get_run_journal(&operator, req).await.unwrap();
    let first = journal.entries.first().map(|e| &e.kind);
    assert!(
        matches!(first, Some(JournalKind::ForkFrom { deadline: d, .. }) if *d == deadline),
        "{first:?}"
    );
}

#[then("its deadline is unchanged")]
#[then("the run's deadline is unchanged")]
async fn deadline_unchanged(w: &mut Runs) {
    let kept = w.timeouts.kept.expect("a deadline kept");
    assert_eq!(w.run().await.deadline, Some(kept));
    let journal = w.read_journal().await;
    let first = journal.entries.first().map(|e| &e.kind);
    assert!(
        matches!(first, Some(JournalKind::Created { deadline: Some(d), .. }) if *d == kept),
        "{first:?}"
    );
}

/// XPL-024: the explanation carries the run's deadline too, as every reason does.
#[then(regex = r#"^the reason is failed, with the error "([^"]+)"$"#)]
async fn failed_with_error(w: &mut Runs, code: String) {
    let run = w.run().await;
    let e = w.explained();
    assert_eq!(
        (e.reason.as_str(), e.status, &e.error, e.deadline),
        ("failed", RunStatus::Failed, &run.error, run.deadline)
    );
    let error = e.error.as_ref().expect("an error");
    assert_eq!(
        (error.code.as_deref(), &error.step),
        (Some(code.as_str()), &None)
    );
    assert!(e.deadline.is_some());
}

/// XPL-025: the deadline has passed, and the run is still queued, where a claim would find it.
#[then(regex = r"^the reason is waiting_for_claim, with a deadline (\d+) seconds after the start$")]
async fn waiting_past_deadline(w: &mut Runs, seconds: i64) {
    let run = w.run().await;
    let deadline = Timestamp::from_millis(run.created_at.as_millis() + seconds * 1_000);
    let e = w.explained();
    assert_eq!(
        (e.reason.as_str(), e.status, e.deadline, run.status),
        (
            "waiting_for_claim",
            RunStatus::Queued,
            Some(deadline),
            RunStatus::Queued
        )
    );
    assert!(deadline < w.clock.now(), "the deadline has passed");
}

#[then(regex = r#"^the run reads failed with (?:error code )?"ironflowx.run_timed_out"$"#)]
async fn reads_failed(w: &mut Runs) {
    w.reads_timed_out().await;
}

#[then("its journal's last entry is failed, by embedder:engine")]
async fn last_failed(w: &mut Runs) {
    let operator = w.builder().await;
    let req = GetRunJournalRequest {
        run_id: w.run_id.clone().expect("a run"),
        ..GetRunJournalRequest::default()
    };
    let journal = w.ops().get_run_journal(&operator, req).await.unwrap();
    assert_eq!(journal.next, None);
    let last = journal.entries.last().expect("an entry");
    assert!(
        matches!(&last.kind, JournalKind::Failed { error, lost_leases: None, .. }
            if error.code.as_deref() == Some(TIMED_OUT)),
        "{last:?}"
    );
    assert_eq!(last.by, "embedder:engine".parse::<Emitter>().unwrap());
}

#[then(regex = r#"^event "ironflowx.run.failed" names the run$"#)]
async fn end_event(w: &mut Runs) {
    let operator = w.builder().await;
    let req = ListEventsRequest {
        name: Some("ironflowx.run.failed".into()),
        ..ListEventsRequest::default()
    };
    let page = w.ops().list_events(&operator, req).await.unwrap();
    let named = format!(r#""run_id":"{}""#, w.run_id.clone().expect("a run"));
    let events: Vec<_> = page
        .events
        .iter()
        .filter(|e| String::from_utf8_lossy(&e.data).contains(&named))
        .collect();
    assert_eq!(events.len(), 1, "{page:?}");
    assert_eq!(
        events[0].emitted_by,
        "embedder:engine".parse::<Emitter>().unwrap()
    );
}

#[then("the execution's next call answers that the run has ended")]
async fn next_call_ended(w: &mut Runs) {
    let req = CompleteRunRequest {
        lease: w.lease(),
        steps: 1,
        output: None,
    };
    let end = w.ops().complete_run(&w.executor(), req).await.unwrap();
    assert_eq!(
        (end.status, end.error.and_then(|e| e.code).as_deref()),
        (RunStatus::Failed, Some(TIMED_OUT))
    );
    w.reads_timed_out().await;
}

#[then("the engine refuses it as invalid")]
async fn refused_invalid(w: &mut Runs) {
    w.refused(ErrorKind::Invalid);
}

impl Runs {
    /// The run reads queued in a retry of step 1 "pay" timed out, attempt 1 of `max`.
    async fn reads_retried(&mut self, max: u32) {
        let run = self.run().await;
        let pay = Some(StepRef {
            position: 1,
            name: "pay".into(),
        });
        let error = run.error.as_ref().expect("an error");
        assert_eq!(
            (
                run.status,
                error.code.as_deref(),
                &error.step,
                run.lease_until
            ),
            (RunStatus::Queued, Some(STEP_TIMED_OUT), &pay, None)
        );
        assert!(
            run.due_at.is_some_and(|due| due > self.clock.now()),
            "{run:?}"
        );
        let operator = self.builder().await;
        let req = ironflowx_proto::ExplainRunRequest {
            run_id: run.run_id.to_string(),
        };
        let e = self.ops().explain_run(&operator, req).await.unwrap();
        assert_eq!(
            (e.reason.as_str(), e.attempt, e.max_attempts),
            ("retry_delay", Some(1), Some(max))
        );
    }

    async fn completes_pay(&mut self) -> Result<ironflowx_proto::CompleteStepResponse, OpError> {
        let req = CompleteStepRequest {
            lease: self.lease(),
            position: 1,
            output: Some(b"1".to_vec()),
        };
        self.ops().complete_step(&self.executor(), req).await
    }
}

#[then(
    regex = r#"^the run reads queued, due now, and step 1 has failed for good with "ironflowx.step_timed_out"$"#
)]
async fn reads_failed_for_good(w: &mut Runs) {
    let run = w.run().await;
    let now = Some(w.clock.now());
    assert_eq!(
        (run.status, run.due_at, run.lease_until),
        (RunStatus::Queued, now, None),
        "{run:?}"
    );
    w.failed_for_good(1).await;
}

#[then(regex = r#"^step 1 has failed for good with "ironflowx.step_timed_out", attempt (\d+)$"#)]
async fn step_failed_for_good(w: &mut Runs, attempt: u32) {
    w.failed_for_good(attempt).await;
}

#[when(regex = r#"^a second execution claims the run and begins step 1 "pay"$"#)]
async fn second_begins(w: &mut Runs) {
    w.claim_leased(LEASE).await;
    let req = BeginStepRequest {
        lease: w.lease(),
        position: 1,
        name: "pay".into(),
        ..BeginStepRequest::default()
    };
    let begun = w.ops().begin_step(&w.executor(), req).await.unwrap();
    w.timeouts.begun = Some(begun);
}

#[then(regex = r#"^the engine answers failed with "ironflowx.step_timed_out"$"#)]
fn answers_step_timed_out(w: &mut Runs) {
    let begun = w.timeouts.begun.as_ref().expect("a begin");
    let BeginStepResponse::Failed { error } = begun else {
        panic!("failed: {begun:?}");
    };
    let pay = Some(StepRef {
        position: 1,
        name: "pay".into(),
    });
    assert_eq!(
        (error.code.as_deref(), &error.step),
        (Some(STEP_TIMED_OUT), &pay)
    );
}

impl Runs {
    /// Step 1's one failure in the journal is the engine's step timeout, final: it has no due time,
    /// at `attempt`.
    async fn failed_for_good(&mut self, attempt: u32) {
        let journal = self.read_journal().await;
        let failures: Vec<_> = journal
            .entries
            .iter()
            .filter_map(|e| match &e.kind {
                JournalKind::StepFailed {
                    position: 1,
                    error,
                    attempt,
                    due_at,
                    ..
                } => Some((error.code.clone(), *attempt, *due_at, e.by.to_string())),
                _ => None,
            })
            .collect();
        let engine = (
            Some(STEP_TIMED_OUT.to_owned()),
            attempt,
            None,
            "embedder:engine".to_owned(),
        );
        assert_eq!(failures, [engine], "{journal:?}");
    }
}
