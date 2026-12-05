//! `sleep.feature`, on the scenario's `Runs`, function "remind". "The operator" is the builder's
//! key. Under either adapter the clock is the scenario's `ManualClock`: "the clock reaches the due
//! time" steps it there, and nothing else wakes a sleep.

use std::time::Duration;

use cucumber::{given, then, when};
use ironflowx_core::{Clock, ErrorKind, Timestamp};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, ClaimRunRequest, CompleteStepRequest, FailRunRequest,
    FailStepRequest, FailStepResponse, ForkRunRequest, JournalKind, OpError, Operations, RunStatus,
    StartRunRequest, StepRef,
};

use super::Runs;

const PAIR: &str = "remind@v1";
const OUTPUT: &[u8] = br#"{"loaded":true}"#;

/// What a sleep scenario keeps between its steps.
#[derive(Default)]
pub struct State {
    /// When the sleep began, and when it is due.
    pub(super) began: Option<Timestamp>,
    pub(super) due: Option<Timestamp>,
    /// What each begin of the scenario answered, in order.
    answers: Vec<BeginStepResponse>,
    /// The ledger's log, and the run and its journal, before a call that must append nothing.
    log: Vec<(std::ffi::OsString, Vec<u8>)>,
    seen: Option<(ironflowx_proto::Run, Vec<ironflowx_proto::JournalEntry>)>,
    /// A begin or a fork the engine refused.
    refused: Option<OpError>,
}

impl Runs {
    async fn start_remind(&mut self) {
        let builder = self.builder().await;
        let req = StartRunRequest {
            function: "remind".into(),
            ..StartRunRequest::default()
        };
        let started = self.ops().start_run(&builder, req).await.unwrap();
        self.run_id = Some(started.run_id.to_string());
    }

    /// The executor claims the run, due now: the claim's execution.
    async fn claim_remind(&mut self) -> u32 {
        let code = self.run().await.code;
        let pair = format!("remind@{code}");
        let claim = self.claim(&self.executor(), &[&pair]).await.unwrap();
        let claim = claim.expect("a due run");
        assert_eq!(Some(claim.lease.run.to_string()), self.run_id);
        self.lease = Some(claim.lease.to_string());
        claim.lease.execution
    }

    async fn begin_sleep(&mut self, position: u32, name: &str, seconds: Option<u32>) {
        self.tick();
        let req = BeginStepRequest {
            lease: self.lease(),
            position,
            name: name.into(),
            sleep_seconds: seconds,
            sleep_until: None,
            timeout_seconds: None,
            ..BeginStepRequest::default()
        };
        let answer = self.ops().begin_step(&self.executor(), req).await.unwrap();
        self.sleep.answers.push(answer);
    }

    /// Keeps the log, the run and its journal, for "nothing is appended".
    pub(super) async fn keep_seen(&mut self) {
        self.sleep.log = self.folded_log().await;
        self.sleep.seen = Some((self.run().await, self.read_journal().await.entries));
    }

    /// Nothing was appended since [`Self::keep_seen`]: what a remote client can see, then the
    /// committed log, which this test's engine keeps.
    pub(super) async fn nothing_appended(&mut self) {
        let now = (self.run().await, self.read_journal().await.entries);
        assert_eq!(
            self.sleep.seen.as_ref(),
            Some(&now),
            "the run or its journal changed"
        );
        assert!(self.sleep.log == self.folded_log().await, "the log changed");
    }

    async fn complete_load(&mut self) {
        self.tick();
        let req = CompleteStepRequest {
            lease: self.lease(),
            position: 1,
            output: Some(OUTPUT.to_vec()),
        };
        self.ops()
            .complete_step(&self.executor(), req)
            .await
            .unwrap();
    }

    /// The scenario's last begin answered sleeping: its due time is kept.
    fn slept(&mut self) -> Timestamp {
        let Some(BeginStepResponse::Sleeping { due_at }) = self.sleep.answers.last() else {
            panic!("not sleeping: {:?}", self.sleep.answers.last());
        };
        self.sleep.began = Some(self.clock.now());
        self.sleep.due = Some(*due_at);
        *due_at
    }

    /// A run of "remind" whose execution 1 completed step 1 "load", if `position` is 2, and sleeps
    /// in step `position` "nap" for `seconds`.
    async fn sleeps_in(&mut self, position: u32, seconds: u32) {
        self.start_remind().await;
        assert_eq!(self.claim_remind().await, 1);
        if position == 2 {
            self.begin_sleep(1, "load", None).await;
            self.complete_load().await;
        }
        self.begin_sleep(position, "nap", Some(seconds)).await;
        let due = self.slept();
        let asked = self.clock.now().as_millis() + i64::from(seconds) * 1_000;
        assert_eq!(
            due,
            Timestamp::from_millis(asked),
            "the begin answers the wake asked for"
        );
    }

    /// Steps the clock to the sleep's due time.
    fn reach_due(&mut self) {
        let due = self.sleep.due.expect("a sleep");
        self.clock
            .step(due.as_millis() - self.clock.now().as_millis());
    }

    fn answer(&self, nth_last: usize) -> &BeginStepResponse {
        let answers = &self.sleep.answers;
        &answers[answers.len() - 1 - nth_last]
    }
}

// ---- Givens ----

#[given(regex = r#"^an execution of a run of "remind" completed step 1 "load"$"#)]
async fn completed_load(w: &mut Runs) {
    w.start_remind().await;
    w.claim_remind().await;
    w.begin_sleep(1, "load", None).await;
    w.complete_load().await;
}

#[given(regex = r#"^an execution of a run of "remind"$"#)]
async fn an_execution(w: &mut Runs) {
    w.start_remind().await;
    assert_eq!(w.claim_remind().await, 1);
}

#[given(regex = r#"^a run of "remind" sleeps in step (\d+) "nap" for (\d+) seconds$"#)]
async fn sleeps(w: &mut Runs, position: u32, seconds: u32) {
    w.sleeps_in(position, seconds).await;
}

#[given(regex = r#"^a run of "remind" slept in step 2 "nap" and execution 2 claimed it when due$"#)]
async fn slept_and_claimed(w: &mut Runs) {
    w.sleeps_in(2, 3600).await;
    w.reach_due();
    assert_eq!(w.claim_remind().await, 2);
}

#[given(
    regex = r#"^a run of "remind" slept in step 1 "nap" and woke, and execution 2 completed the sleep$"#
)]
async fn slept_and_completed(w: &mut Runs) {
    w.sleeps_in(1, 3600).await;
    w.reach_due();
    assert_eq!(w.claim_remind().await, 2);
    w.begin_sleep(1, "nap", Some(3600)).await;
    let null = BeginStepResponse::Completed {
        output: b"null".to_vec(),
    };
    assert_eq!(w.answer(0), &null);
}

#[given(
    regex = r#"^an execution of a run of "remind" failed step 1 "load" once, to be retried, and a later one completed it$"#
)]
async fn retried_load(w: &mut Runs) {
    w.start_remind().await;
    assert_eq!(w.claim_remind().await, 1);
    w.begin_sleep(1, "load", None).await;
    w.tick();
    let req = FailStepRequest {
        lease: w.lease(),
        position: 1,
        message: "not yet".into(),
        ..FailStepRequest::default()
    };
    let failed = w.ops().fail_step(&w.executor(), req).await.unwrap();
    let FailStepResponse::Retry { due_at } = failed else {
        panic!("not retried: {failed:?}");
    };
    w.clock.step(due_at.as_millis() - w.clock.now().as_millis());
    assert_eq!(w.claim_remind().await, 2);
    w.begin_sleep(1, "load", None).await;
    assert_eq!(
        w.answer(0),
        &BeginStepResponse::Run {
            attempt: 2,
            timeout_at: None
        }
    );
    w.complete_load().await;
}

#[given(regex = r#"^the operator relabelled it to "v2"$"#)]
async fn relabelled(w: &mut Runs) {
    let run_id = w.run_id();
    w.relabel(run_id, "v2", false).await;
    assert!(w.relabelled().changed);
}

#[given(regex = r#"^the run woke, completed step 2 and failed for good in step 3$"#)]
async fn woke_and_failed(w: &mut Runs) {
    w.reach_due();
    assert_eq!(w.claim_remind().await, 2);
    w.begin_sleep(1, "load", None).await;
    w.begin_sleep(2, "nap", Some(3600)).await;
    w.begin_sleep(3, "send", None).await;
    assert_eq!(
        w.answer(0),
        &BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    w.tick();
    let req = FailStepRequest {
        lease: w.lease(),
        position: 3,
        message: "bounced".into(),
        final_failure: true,
        ..FailStepRequest::default()
    };
    w.ops().fail_step(&w.executor(), req).await.unwrap();
    w.tick();
    let req = FailRunRequest {
        lease: w.lease(),
        failed_step: Some(3),
        ..FailRunRequest::default()
    };
    w.ops().fail_run(&w.executor(), req).await.unwrap();
    assert_eq!(w.run().await.status, RunStatus::Failed);
}

// ---- Whens ----

#[when(regex = r#"^the operator relabels it to "v2"$"#)]
async fn relabels(w: &mut Runs) {
    relabelled(w).await;
}

#[when("the operator forks it from step 3")]
async fn forks(w: &mut Runs) {
    w.tick();
    let operator = w.builder().await;
    let req = ForkRunRequest {
        run_id: w.run_id(),
        from_step: 3,
        code: None,
        idempotency_key: None,
    };
    let fork = w.ops().fork_run(&operator, req).await.unwrap();
    w.run_id = Some(fork.run_id.to_string());
}

#[when(regex = r#"^it begins step 2 "nap" with sleep_seconds 3600$"#)]
async fn begins_sleep(w: &mut Runs) {
    w.begin_sleep(2, "nap", Some(3600)).await;
}

#[when(regex = r#"^the executor claims "remind@v1" with nothing else queued$"#)]
fn claims_waiting(w: &mut Runs) {
    // The claim is sent when the clock moves, in the next step but one, so that the two run at
    // once; that step shows it waited.
    w.waiting = true;
}

#[when("the clock reaches the due time")]
async fn clock_reaches_due(w: &mut Runs) {
    assert!(w.waiting, "a waiting claim");
    let due = w.sleep.due.expect("a sleep");
    let req = ClaimRunRequest {
        functions: vec![PAIR.into()],
        wait_seconds: Some(20),
        ..ClaimRunRequest::default()
    };
    let (tx, readings) = std::sync::mpsc::channel();
    *w.told.lock().unwrap() = Some(tx);
    let claim = {
        let (ops, executor) = (w.ops(), w.executor());
        let mut claim = std::pin::pin!(ops.claim_run(&executor, req));
        // Its admission and two reads, through either adapter: it found the run not due and waits.
        let mut read = 0;
        while read < 3 {
            tokio::select! {
                biased;
                early = &mut claim => panic!("the claim answered before the due time: {early:?}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
            read += readings.try_iter().count();
        }
        *w.told.lock().unwrap() = None;
        w.clock.step(due.as_millis() - w.clock.now().as_millis());
        tokio::time::timeout(Duration::from_secs(15), claim)
            .await
            .expect("the claim took the run once due")
    };
    w.claim = Some(claim);
}

#[when(
    regex = r#"^execution 2 begins step 1 "load" and then step 2 "nap" with sleep_seconds 3600$"#
)]
async fn replays(w: &mut Runs) {
    w.begin_sleep(1, "load", None).await;
    w.begin_sleep(2, "nap", Some(3600)).await;
}

#[when(regex = r#"^execution 2 begins step 2 "nap" again$"#)]
async fn begins_again(w: &mut Runs) {
    w.keep_seen().await;
    w.begin_sleep(2, "nap", Some(3600)).await;
}

#[when(
    regex = r#"^the execution begins step 2 "nap" with sleep_seconds 60 and the run wakes and is claimed$"#
)]
async fn sleeps_and_wakes(w: &mut Runs) {
    w.begin_sleep(2, "nap", Some(60)).await;
    w.slept();
    w.reach_due();
    assert_eq!(w.claim_remind().await, 3);
}

#[when("the clock reaches the due time and the operator asks again")]
async fn due_and_asks(w: &mut Runs) {
    w.reach_due();
    let run_id = w.run_id();
    w.ask(run_id).await;
}

#[when(regex = r#"^it begins step 1 "nap" with sleep_until one minute ago$"#)]
async fn begins_sleep_passed(w: &mut Runs) {
    w.tick();
    let req = BeginStepRequest {
        lease: w.lease(),
        position: 1,
        name: "nap".into(),
        sleep_until: Some(Timestamp::from_millis(w.clock.now().as_millis() - 60_000)),
        timeout_seconds: None,
        ..BeginStepRequest::default()
    };
    let answer = w.ops().begin_step(&w.executor(), req).await.unwrap();
    w.sleep.answers.push(answer);
}

#[when(
    regex = r#"^it begins step 1 "nap" with (sleep_seconds (\d+)|sleep_until 367 days ahead|sleep_seconds 60 and once|sleep_seconds 60 and an input|sleep_seconds 60 and timeout_seconds 5)$"#
)]
async fn begins_refused(w: &mut Runs, fields: String, seconds: String) {
    w.keep_seen().await;
    w.tick();
    let mut req = BeginStepRequest {
        lease: w.lease(),
        position: 1,
        name: "nap".into(),
        sleep_seconds: Some(60),
        ..BeginStepRequest::default()
    };
    match fields.as_str() {
        "sleep_until 367 days ahead" => {
            let at = w.clock.now().as_millis() + 367 * 86_400_000;
            (req.sleep_seconds, req.sleep_until) = (None, Some(Timestamp::from_millis(at)));
        }
        "sleep_seconds 60 and once" => req.once = true,
        "sleep_seconds 60 and an input" => req.input = Some(b"{}".to_vec()),
        "sleep_seconds 60 and timeout_seconds 5" => req.timeout_seconds = Some(5),
        _ => req.sleep_seconds = Some(seconds.parse().unwrap()),
    }
    let refused = w.ops().begin_step(&w.executor(), req).await.unwrap_err();
    w.sleep.refused = Some(refused);
}

#[when("the operator forks the run from step 2")]
async fn forks_from_2(w: &mut Runs) {
    w.keep_seen().await;
    w.tick();
    let operator = w.builder().await;
    let req = ForkRunRequest {
        run_id: w.run_id(),
        from_step: 2,
        code: None,
        idempotency_key: None,
    };
    let refused = w.ops().fork_run(&operator, req).await.unwrap_err();
    w.sleep.refused = Some(refused);
}

#[when("the engine is reopened in place, with read.db deleted")]
async fn reopened_rebuilt(w: &mut Runs) {
    super::journal::rebuilt(w).await;
}

// ---- Thens ----

#[then("the engine answers sleeping, due one hour after the begin")]
fn answers_sleeping(w: &mut Runs) {
    let due = w.slept();
    let began = w.sleep.began.unwrap();
    assert_eq!(due.as_millis() - began.as_millis(), 3_600_000);
}

#[then("the run reads queued, due then, with no lease")]
async fn reads_queued(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.due_at, run.lease_until, run.execution),
        (RunStatus::Queued, w.sleep.due, None, 1)
    );
}

#[then(regex = r#"^the execution's next begin-step is a conflict, "this execution is over"$"#)]
async fn next_begin_conflicts(w: &mut Runs) {
    let req = BeginStepRequest {
        lease: w.lease(),
        position: 3,
        name: "send".into(),
        ..BeginStepRequest::default()
    };
    let e = w.ops().begin_step(&w.executor(), req).await.unwrap_err();
    assert_eq!(
        (e.kind, e.hint.as_deref()),
        (ErrorKind::Conflict, Some("this execution is over")),
        "{e:?}"
    );
}

#[then("its release answers the sleep's due time")]
async fn release_answers_due(w: &mut Runs) {
    let released = w.release(&w.executor(), &w.lease()).await.unwrap();
    assert_eq!(Some(released), w.sleep.due);
}

#[then("the claim waits")]
fn claim_waits(w: &mut Runs) {
    // Nothing to see yet: the claim is sent with the clock's move, the next step, which fails if
    // it answers before the due time.
    assert!(w.waiting, "a waiting claim");
}

#[then("the claim takes the run with execution 2")]
fn claim_takes(w: &mut Runs) {
    let claim = w.claim.as_ref().expect("a claim").as_ref().unwrap();
    let claim = claim.as_ref().expect("a run");
    assert_eq!(Some(claim.lease.run.to_string()), w.run_id);
    assert_eq!(claim.lease.execution, 2);
}

#[then("step 1 answers its recorded output, and step 2 answers completed with output null")]
fn replay_answers(w: &mut Runs) {
    let recorded = BeginStepResponse::Completed {
        output: OUTPUT.to_vec(),
    };
    let null = BeginStepResponse::Completed {
        output: b"null".to_vec(),
    };
    assert_eq!((w.answer(1), w.answer(0)), (&recorded, &null));
}

#[then("it answers completed with output null and nothing is appended")]
async fn completes_once(w: &mut Runs) {
    let null = BeginStepResponse::Completed {
        output: b"null".to_vec(),
    };
    assert_eq!(w.answer(0), &null);
    w.nothing_appended().await;
}

#[then("the engine answers completed with output null")]
fn answers_null(w: &mut Runs) {
    let null = BeginStepResponse::Completed {
        output: b"null".to_vec(),
    };
    assert_eq!(w.answer(0), &null);
}

#[then("the execution goes on holding the run")]
async fn goes_on_holding(w: &mut Runs) {
    let run = w.run().await;
    let lease_until = Timestamp::from_millis(w.clock.now().as_millis() + 60_000);
    assert_eq!(
        (run.status, run.execution, run.lease_until, run.due_at),
        (RunStatus::Running, 1, Some(lease_until), None)
    );
    w.begin_sleep(2, "send", None).await;
    assert_eq!(
        w.answer(0),
        &BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
}

#[then(regex = r"^the (engine refuses it|fork is refused) as invalid with reason (\w+)$")]
async fn refused_invalid(w: &mut Runs, refused: String, reason: String) {
    let e = w.sleep.refused.as_ref().expect("a refusal");
    assert_eq!(
        (e.kind, e.reason.as_deref()),
        (ErrorKind::Invalid, Some(reason.as_str())),
        "{e:?}"
    );
    // TMR-006 says "nothing is appended" in a step of its own; TMR-007's fork does not.
    if refused == "fork is refused" {
        w.nothing_appended().await;
    }
}

#[then("nothing is appended")]
async fn nothing_appended(w: &mut Runs) {
    w.nothing_appended().await;
}

#[then(
    "it holds one step_began, with sleep_until 60 seconds after its begin, and no step_completed"
)]
fn pending_sleep_journal(w: &mut Runs) {
    let began = w.sleep.began.expect("a sleep");
    let due = Timestamp::from_millis(began.as_millis() + 60_000);
    let kinds: Vec<_> = w.entries().iter().map(|e| &e.kind).collect();
    let [began] = kinds.as_slice() else {
        panic!("one entry: {kinds:?}");
    };
    let expected = JournalKind::StepBegan {
        execution: 1,
        position: 1,
        name: "nap".into(),
        once: false,
        input: None,
        sleep_until: Some(due),
        deadline: None,
    };
    assert_eq!(*began, &expected);
}

#[then("the run reads queued, due at the same time")]
async fn reads_queued_same(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.due_at, run.lease_until, run.execution),
        (RunStatus::Queued, w.sleep.due, None, 1)
    );
}

#[then("when the clock reaches it, a claim takes the run")]
async fn claim_when_due(w: &mut Runs) {
    w.clock
        .step(w.sleep.due.unwrap().as_millis() - w.clock.now().as_millis() - 1);
    let early = w.claim(&w.executor(), &[PAIR]).await.unwrap();
    assert_eq!(early, None, "claimed a millisecond early");
    w.reach_due();
    assert_eq!(w.claim_remind().await, 2);
}

#[then("step 1's attempt count is 2, step 2's is 1, and the run has lost no lease")]
async fn attempts(w: &mut Runs) {
    let journal = w.read_journal().await;
    let began = |at: u32| {
        let at = |e: &&ironflowx_proto::JournalEntry| matches!(e.kind, JournalKind::StepBegan { position, .. } if position == at);
        journal.entries.iter().filter(at).count()
    };
    assert_eq!((began(1), began(2)), (2, 1));
    // The attempts reported: step 1's first, retried as its second (the begin answered
    // attempt 2), and none of step 2, the sleep.
    let failed: Vec<_> = journal
        .entries
        .iter()
        .filter_map(|e| match &e.kind {
            JournalKind::StepFailed {
                position, attempt, ..
            } => Some((*position, *attempt)),
            _ => None,
        })
        .collect();
    assert_eq!(failed, [(1, 1)], "step 1 failed once, as attempt 1");
    let run = w.run().await;
    assert_eq!(
        (run.status, run.execution, run.lost_leases),
        (RunStatus::Running, 3, 0)
    );
}

#[then(
    "it holds created, claimed, step_began with sleep_until, released with that due time, claimed, step_completed with output null"
)]
fn sleep_journal(w: &mut Runs) {
    let due = w.sleep.due.expect("a sleep");
    let kinds: Vec<_> = w.entries().iter().map(|e| &e.kind).collect();
    let [created, claimed, began, released, claimed_again, completed] = kinds.as_slice() else {
        panic!("six entries: {kinds:?}");
    };
    assert!(
        matches!(created, JournalKind::Created { .. }),
        "{created:?}"
    );
    assert!(
        matches!(claimed, JournalKind::Claimed { execution: 1, .. }),
        "{claimed:?}"
    );
    assert!(
        matches!(began, JournalKind::StepBegan { execution: 1, position: 1, sleep_until: Some(at), .. } if *at == due),
        "{began:?}"
    );
    assert!(
        matches!(released, JournalKind::Released { execution: 1, due_at } if *due_at == due),
        "{released:?}"
    );
    assert!(
        matches!(claimed_again, JournalKind::Claimed { execution: 2, .. }),
        "{claimed_again:?}"
    );
    assert!(
        matches!(completed, JournalKind::StepCompleted { execution: 2, position: 1, output } if output == b"null"),
        "{completed:?}"
    );
}

#[then(regex = r#"^it reads queued with code "v2", due at the same time$"#)]
async fn relabelled_reads(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(
        (run.status, run.code.as_str(), run.due_at, run.lease_until),
        (RunStatus::Queued, "v2", w.sleep.due, None)
    );
}

#[then(regex = r#"^the fork carries step 2 "nap" with output null, and does not sleep again$"#)]
async fn fork_carries_sleep(w: &mut Runs) {
    assert_eq!(w.claim_remind().await, 1);
    w.begin_sleep(1, "load", None).await;
    w.begin_sleep(2, "nap", Some(3600)).await;
    let recorded = BeginStepResponse::Completed {
        output: OUTPUT.to_vec(),
    };
    let null = BeginStepResponse::Completed {
        output: b"null".to_vec(),
    };
    assert_eq!((w.answer(1), w.answer(0)), (&recorded, &null));
    let run = w.run().await;
    assert_eq!(
        (run.status, run.lease_until.is_some()),
        (RunStatus::Running, true)
    );
}

#[then("the reason is sleeping, with the same due_at")]
fn reason_sleeping_still(w: &mut Runs) {
    let e = w.explained();
    assert_eq!(
        (e.reason.as_str(), e.status, e.due_at),
        ("sleeping", RunStatus::Queued, w.sleep.due)
    );
}

#[then(regex = r#"^the reason is sleeping, with due_at, step 2 "nap"$"#)]
fn reason_sleeping(w: &mut Runs) {
    let e = w.explained();
    let step = StepRef {
        position: 2,
        name: "nap".into(),
    };
    assert_eq!(
        (e.reason.as_str(), e.status, e.due_at, e.step.as_ref()),
        ("sleeping", RunStatus::Queued, w.sleep.due, Some(&step))
    );
}
