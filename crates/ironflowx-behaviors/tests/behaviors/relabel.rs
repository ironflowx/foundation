//! The scenarios of `relabel.feature`, on the scenario's `Runs`. "The operator" is the
//! builder's key, and "the ended execution" the one that held the run when it was relabelled.

use std::ffi::OsString;

use cucumber::{given, then, when};
use ironflowx_core::{Clock, Emitter, ErrorKind, Timestamp};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, ClaimRunRequest, CompleteStepRequest,
    CompleteStepResponse, FailRunRequest, FailStepRequest, FailStepResponse, HeartbeatRequest,
    HeartbeatResponse, JournalKind, ListRunsRequest, OpError, Operations, RelabelRunRequest,
    RelabelRunResponse, ReleaseRunRequest, Run, RunStatus,
};

use super::{Call, Runs, call, scopes};

/// What a relabel scenario keeps between its steps.
#[derive(Default)]
pub struct State {
    /// What the last relabel answered.
    answer: Option<Result<RelabelRunResponse, OpError>>,
    /// The run as it read before the last relabel.
    pub(super) before: Option<Run>,
    /// The ledger's log before the last relabel.
    pub(super) log: Vec<(OsString, Vec<u8>)>,
    /// The lease of the execution that held the run when it was relabelled.
    first_lease: Option<String>,
    /// What the last step call answered, and each call of a step that makes several.
    step: Option<Result<Answer, OpError>>,
    calls: Vec<Result<(), OpError>>,
    beat: Option<HeartbeatResponse>,
    /// The run IDs of each page a list read.
    listed: Vec<Vec<String>>,
    /// When the last retry made the run due.
    pub(super) due: Option<Timestamp>,
}

/// A step call's answer.
#[derive(Debug)]
pub enum Answer {
    Begun(BeginStepResponse),
    Completed(CompleteStepResponse),
}

/// The emitter a key's records name: its ID, from its text `ixk_<ID>_<secret>`.
pub(super) fn by(key: &str) -> Emitter {
    format!("key:{}", &key[4..40]).parse().unwrap()
}

impl Runs {
    /// The ledger's log; a read before it makes the engine fold what it committed.
    pub(super) async fn folded_log(&self) -> Vec<(OsString, Vec<u8>)> {
        let _ = self.run().await;
        self.log().await
    }

    /// The next record's time: a second after the last.
    pub(super) fn tick(&mut self) {
        self.clock.step(1_000);
    }

    pub(super) fn run_id(&self) -> String {
        self.run_id.clone().expect("a run")
    }

    /// Steps the clock to when the run is due.
    pub(super) fn come_due(&mut self) {
        let due = self.relabel.due.expect("a due time");
        self.clock
            .step(due.as_millis() - self.clock.now().as_millis());
    }

    /// Steps the clock to when the run is due, if a retry made it due ahead.
    pub(super) fn come_due_if_ahead(&mut self) {
        if self.relabel.due.is_some_and(|due| due > self.clock.now()) {
            self.come_due();
        }
    }

    /// The executor claims the run as `charge@v1`, which must take it.
    pub(super) async fn claim_v1(&mut self) {
        assert!(self.claim_on("v1").await, "charge@v1 took nothing");
    }

    /// Relabels `run_id` to `code` as the operator, with `if_unheld`, keeping the answer, the run
    /// as it reads before and after, the log before, and the lease of the execution that held it.
    pub(super) async fn relabel(&mut self, run_id: String, code: &str, if_unheld: bool) {
        let operator = self.builder().await;
        let req = RelabelRunRequest {
            run_id,
            code: code.into(),
            if_unheld,
        };
        self.relabel_by(&operator, req).await;
    }

    /// Sends `req` as `cx`, keeping what [`Self::relabel`] keeps.
    pub(super) async fn relabel_by(&mut self, cx: &Call, req: RelabelRunRequest) {
        let run_id = req.run_id.clone();
        let exists = self.run_id.as_ref() == Some(&run_id);
        if exists {
            self.relabel.log = self.folded_log().await;
            self.relabel.before = Some(self.run().await);
        }
        self.relabel.first_lease = self.lease.clone();
        self.tick();
        self.answered(self.ops().relabel_run(cx, req).await);
        if exists {
            // For "the run is as it was" after the calls that follow.
            self.before = Some(self.run().await);
        }
    }

    /// Keeps a relabel's answer; a refusal is the call's outcome too, for the shared refusal
    /// steps.
    fn answered(&mut self, answer: Result<RelabelRunResponse, OpError>) {
        self.outcome = Some(answer.as_ref().map(drop).map_err(Clone::clone));
        self.subject = "run";
        self.relabel.answer = Some(answer);
    }

    pub(super) fn relabelled(&self) -> &RelabelRunResponse {
        match self.relabel.answer.as_ref().expect("a relabel") {
            Ok(answer) => answer,
            Err(e) => panic!("the relabel was refused: {e:?}"),
        }
    }

    fn refusal(&self) -> &OpError {
        match self.relabel.answer.as_ref().expect("a relabel") {
            Err(e) => e,
            Ok(answer) => panic!("the relabel was answered: {answer:?}"),
        }
    }

    /// An executor of `charge@<code>` claims the run without waiting: whether it took it. Its
    /// lease is the run's lease from then on.
    async fn claim_on(&mut self, code: &str) -> bool {
        self.tick();
        let req = ClaimRunRequest {
            functions: vec![format!("charge@{code}")],
            lease_seconds: Some(10),
            wait_seconds: Some(0),
        };
        let run_id = self.run_id();
        let (operator, executor) = (self.builder().await, self.executor());
        let claim =
            crate::claim::claim_after_fold(self.ops(), &operator, Some(&run_id), &executor, req);
        let Some(claim) = claim.await.unwrap() else {
            return false;
        };
        assert_eq!(claim.lease.run.to_string(), run_id);
        self.lease = Some(claim.lease.to_string());
        true
    }

    fn first_lease(&self) -> String {
        self.relabel
            .first_lease
            .clone()
            .expect("a relabelled execution")
    }

    async fn begin_as(&mut self, lease: String, position: u32, name: &str, once: bool) {
        self.tick();
        let req = BeginStepRequest {
            lease,
            position,
            name: name.into(),
            once,
            input: None,
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        };
        let answer = self.ops().begin_step(&self.executor(), req).await;
        self.relabel.step = Some(answer.map(Answer::Begun));
    }

    pub(super) async fn complete_as(
        &mut self,
        lease: String,
        position: u32,
    ) -> Result<(), OpError> {
        self.tick();
        let req = CompleteStepRequest {
            lease,
            position,
            output: Some(b"{\"again\": true}".to_vec()),
        };
        let answer = self.ops().complete_step(&self.executor(), req).await;
        let done = answer.as_ref().map(drop).map_err(Clone::clone);
        self.relabel.step = Some(answer.map(Answer::Completed));
        done
    }

    fn step_answer(&self) -> &Answer {
        match self.relabel.step.as_ref().expect("a step call") {
            Ok(answer) => answer,
            Err(e) => panic!("the call was refused: {e:?}"),
        }
    }

    /// Fails step 1 "pay", to be retried in 2 seconds: when the run is due.
    pub(super) async fn fail_pay(&mut self) {
        self.tick();
        let req = FailStepRequest {
            lease: self.lease(),
            position: 1,
            code: Some("declined".into()),
            message: "declined".into(),
            final_failure: false,
            retry_after_seconds: Some(2),
        };
        let answer = self.ops().fail_step(&self.executor(), req).await.unwrap();
        let FailStepResponse::Retry { due_at } = answer else {
            panic!("a retry: {answer:?}");
        };
        self.relabel.due = Some(due_at);
    }
}

fn conflict(e: &OpError, hint: &str) {
    assert_eq!(
        (e.kind, e.hint.as_deref()),
        (ErrorKind::Conflict, Some(hint)),
        "{e:?}"
    );
}

// ---- Givens ----

#[given(regex = r#"^an execution failed step 1 "pay" twice, and the run is due in 2 seconds$"#)]
async fn failed_twice(w: &mut Runs) {
    w.start().await;
    w.claim_v1().await;
    w.begin_as(w.lease(), 1, "pay", false).await;
    w.fail_pay().await;
    w.come_due();
    w.claim_v1().await;
    w.begin_as(w.lease(), 1, "pay", false).await;
    w.fail_pay().await;
    let due = w.relabel.due.unwrap().as_millis() - w.clock.now().as_millis();
    // The second failure's 2 s, with up to a tenth more of jitter; `retry_after_seconds` floors it.
    assert!((2_000..2_200).contains(&due), "due in {due} ms");
}

#[given(regex = r#"^a run of "charge" that (completed|failed)$"#)]
async fn ended(w: &mut Runs, how: String) {
    w.start().await;
    w.claim_v1().await;
    if how == "completed" {
        w.end(0, None).await;
    } else {
        let req = FailRunRequest {
            lease: w.lease(),
            message: Some("declined".into()),
            final_failure: Some(true),
            ..FailRunRequest::default()
        };
        w.ops().fail_run(&w.executor(), req).await.unwrap();
    }
}

#[given(
    regex = r"^a run that lost its lease nine times in a row, and whose lease's deadline has passed again$"
)]
async fn lost_nine(w: &mut Runs) {
    w.start().await;
    w.claim_v1().await;
    for _ in 0..9 {
        w.clock.step(10_001);
        w.claim_v1().await;
    }
    w.clock.step(10_001);
    assert_eq!(w.run().await.lost_leases, 9);
}

#[given(
    regex = r#"^an execution completed step 1 "reserve" with output (\{.*\}) and began step 2 "pay"(, marked once)?$"#
)]
async fn completed_and_began(w: &mut Runs, output: String, once: String) {
    w.start().await;
    w.claim_v1().await;
    w.completes(1, "reserve", output.as_bytes()).await;
    w.begin_as(w.lease(), 2, "pay", !once.is_empty()).await;
    let begun = w.step_answer();
    assert!(
        matches!(
            begun,
            Answer::Begun(BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            })
        ),
        "{begun:?}"
    );
}

#[given(
    regex = r#"^three runs of "charge" on "v1", of which the operator relabelled one to "v2"$"#
)]
async fn three_runs(w: &mut Runs) {
    for _ in 0..3 {
        w.start().await;
    }
    let relabelled = w.started[1].clone();
    w.run_id = Some(relabelled.clone());
    w.relabel(relabelled, "v2", false).await;
    assert!(w.relabelled().changed);
}

#[given(
    regex = r#"^an execution began step 1 "pay", and the operator relabelled the run to "v2"$"#
)]
async fn began_and_relabelled(w: &mut Runs) {
    w.start().await;
    w.claim_v1().await;
    w.begin_as(w.lease(), 1, "pay", false).await;
    let begun = w.step_answer();
    assert!(
        matches!(
            begun,
            Answer::Begun(BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            })
        ),
        "{begun:?}"
    );
    w.relabel(w.run_id(), "v2", false).await;
}

// ---- Relabels ----

#[when(regex = r#"^the operator relabels the run to "([^"]*)"(?:, the label it has)?$"#)]
async fn relabels(w: &mut Runs, code: String) {
    w.relabel(w.run_id(), &code, false).await;
}

#[when(regex = r#"^the operator relabels the run to "([^"]*)" if unheld$"#)]
async fn relabels_if_unheld(w: &mut Runs, code: String) {
    w.relabel(w.run_id(), &code, true).await;
}

#[when(
    regex = r#"^the executor renews its lease past its first deadline, and the operator relabels the run to "([^"]*)" if unheld$"#
)]
async fn renews_then_relabels(w: &mut Runs, code: String) {
    let first = w.run().await.lease_until.expect("a lease");
    w.clock
        .step(first.as_millis() - w.clock.now().as_millis() - 1_000);
    let req = HeartbeatRequest {
        leases: vec![w.lease()],
    };
    // A renewal is to now plus the lease's length, the claim's default 60 s.
    let renewed = Timestamp::from_millis(w.clock.now().as_millis() + 60_000);
    let beat = w.ops().heartbeat(&w.executor(), req).await.unwrap();
    assert_eq!(beat.results, [Ok(renewed)]);
    assert_eq!(w.run().await.lease_until, Some(renewed));
    // Past the deadline the claim set: only the renewal holds the run now.
    w.clock.step(2_000);
    w.relabel(w.run_id(), &code, true).await;
}

#[when(regex = r#"^the operator relabels the run to "([^"]*)" without if_unheld$"#)]
async fn relabels_without(w: &mut Runs, code: String) {
    w.relabel(w.run_id(), &code, false).await;
}

#[when(regex = r#"^the operator relabels a run that does not exist to "([^"]*)"$"#)]
async fn relabels_unknown(w: &mut Runs, code: String) {
    w.relabel("0190b5f0-0000-7000-8000-00000000ffff".into(), &code, false)
        .await;
}

#[when(regex = r#"^a key with scope "read" alone relabels the run to "([^"]*)"$"#)]
async fn reader_relabels(w: &mut Runs, code: String) {
    let reader = call(&w.create(scopes("read")).await);
    let req = RelabelRunRequest {
        run_id: w.run_id(),
        code,
        if_unheld: false,
    };
    let answer = w.ops().relabel_run(&reader, req).await;
    w.answered(answer);
}

#[then(regex = r#"^the answer is the run with code "([^"]*)", changed$"#)]
async fn changed(w: &mut Runs, code: String) {
    let answer = w.relabelled().clone();
    assert!(answer.changed);
    assert_eq!(answer.run.code, code);
    assert_eq!(
        answer.run,
        w.run().await,
        "the answer is the run as it reads"
    );
}

#[then(regex = r"^the answer is the run, not changed(, and it reads as running)?$")]
async fn not_changed(w: &mut Runs, running: String) {
    let answer = w.relabelled().clone();
    assert!(!answer.changed);
    let run = w.run().await;
    assert_eq!(answer.run, run);
    if !running.is_empty() {
        assert_eq!(run.status, RunStatus::Running);
    }
}

#[then("the run keeps its ID, and reads as queued, due as before")]
async fn queued_as_before(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!(run.run_id.to_string(), w.run_id());
    assert_eq!(run.status, RunStatus::Queued);
    // Due when it was started.
    assert_eq!(run.due_at, Some(run.created_at));
}

#[then("the run is due at the same time")]
async fn due_the_same(w: &mut Runs) {
    assert_eq!(w.run().await.due_at, w.relabel.due);
}

#[then("the run reads as queued, due now, with no lost lease and no failure")]
async fn queued_now(w: &mut Runs) {
    let run = w.run().await;
    // The relabel was the last record.
    let now = w.clock.now();
    assert_eq!(
        (run.status, run.due_at, run.lease_until, run.lost_leases),
        (RunStatus::Queued, Some(now), None, 0)
    );
    assert_eq!((run.error, run.body_failures), (None, 0));
}

#[then(regex = r"^it is refused as a conflict, with the reason (\w+)(?: and the hint (.+))?$")]
fn refused_with_reason(w: &mut Runs, reason: String, hint: String) {
    let e = w.refusal();
    assert_eq!(
        (e.kind, e.reason.as_deref()),
        (ErrorKind::Conflict, Some(reason.as_str()))
    );
    if !hint.is_empty() {
        assert_eq!(e.hint.as_deref(), Some(hint.trim_matches('"')));
    }
}

#[then("it is refused as permission denied")]
fn permission_denied(w: &mut Runs) {
    w.refused(ErrorKind::PermissionDenied);
}

#[then("the run reads as it did before the relabel")]
async fn as_before(w: &mut Runs) {
    let was = w
        .relabel
        .before
        .clone()
        .expect("the run before the relabel");
    assert_eq!(w.run().await, was);
}

#[then("the ledger holds no more records than before")]
async fn no_more_records(w: &mut Runs) {
    assert_eq!(w.folded_log().await, w.relabel.log);
}

#[then("the run reads with no lost lease")]
async fn no_lost_lease(w: &mut Runs) {
    assert_eq!(w.run().await.lost_leases, 0);
}

#[then("the run reads as running, with 1 lost lease")]
async fn one_lost_lease(w: &mut Runs) {
    let run = w.run().await;
    assert_eq!((run.status, run.lost_leases), (RunStatus::Running, 1));
}

// ---- Claims and calls ----

#[then(regex = r#"^an executor of "charge@(\w+)" that claims with wait_seconds 0 gets no claim$"#)]
async fn no_claim(w: &mut Runs, code: String) {
    assert!(!w.claim_on(&code).await, "charge@{code} took the run");
}

#[then(regex = r#"^an executor of "charge@(\w+)" claims the run$"#)]
async fn claims_on(w: &mut Runs, code: String) {
    assert!(w.claim_on(&code).await, "charge@{code} took nothing");
}

#[when(
    regex = r#"^an executor of "charge@v2" claims the run and its lease's deadline passes, and it is claimed again$"#
)]
async fn claimed_twice(w: &mut Runs) {
    assert!(w.claim_on("v2").await);
    w.clock.step(10_001);
    assert!(w.claim_on("v2").await);
}

#[when(regex = r#"^(?:the run is due and )?an execution of "charge@v2" begins step 1 "(\w+)"$"#)]
async fn new_label_begins(w: &mut Runs, name: String) {
    if w.relabel.due.is_some() {
        w.come_due();
    }
    assert!(w.claim_on("v2").await, "charge@v2 took the run");
    w.begin_as(w.lease(), 1, &name, false).await;
}

#[then(regex = r#"^an execution of "charge@v2" that begins step 1 "(\w+)" is answered run$"#)]
async fn new_label_runs(w: &mut Runs, name: String) {
    assert!(w.claim_on("v2").await, "charge@v2 took the run");
    w.begin_as(w.lease(), 1, &name, false).await;
    let begun = w.step_answer();
    assert!(
        matches!(
            begun,
            Answer::Begun(BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            })
        ),
        "{begun:?}"
    );
}

#[when(regex = r#"^it begins step 2 "pay", marked once$"#)]
async fn begins_once(w: &mut Runs) {
    w.begin_as(w.lease(), 2, "pay", true).await;
}

#[when(
    regex = r"^an execution of .charge@v2. claims the run, and the ended execution completes step 1 again$"
)]
async fn claimed_then_first_completes(w: &mut Runs) {
    assert!(w.claim_on("v2").await, "charge@v2 took the run");
    let _ = w.complete_as(w.first_lease(), 1).await;
}

#[when(regex = r"^the ended execution completes step 1(?: again)?$")]
async fn first_completes(w: &mut Runs) {
    let _ = w.complete_as(w.first_lease(), 1).await;
}

#[when("it completes step 2, and releases the run")]
async fn completes_and_releases(w: &mut Runs) {
    let completed = w.complete_as(w.first_lease(), 2).await;
    w.tick();
    let req = ReleaseRunRequest {
        lease: w.first_lease(),
    };
    let released = w.ops().release_run(&w.executor(), req).await.map(drop);
    w.relabel.calls = vec![completed, released];
}

#[when("it sends a heartbeat for its lease")]
async fn beats(w: &mut Runs) {
    w.tick();
    let req = HeartbeatRequest {
        leases: vec![w.first_lease()],
    };
    w.relabel.beat = Some(w.ops().heartbeat(&w.executor(), req).await.unwrap());
}

#[then(regex = r#"^the engine answers run, with attempt (\d+)$"#)]
fn answers_run(w: &mut Runs, attempt: u32) {
    match w.step_answer() {
        Answer::Begun(BeginStepResponse::Run { attempt: got, .. }) => assert_eq!(*got, attempt),
        other => panic!("not run: {other:?}"),
    }
}

#[then(regex = r"^the engine answers completed, with (\{.*\})$")]
fn answers_completed(w: &mut Runs, output: String) {
    let got = match w.step_answer() {
        Answer::Begun(BeginStepResponse::Completed { output })
        | Answer::Completed(CompleteStepResponse::Completed { output }) => output,
        other => panic!("not completed: {other:?}"),
    };
    assert_eq!(got, output.as_bytes(), "byte for byte");
}

#[then(regex = r#"^the engine answers failed, with code "([^"]+)"$"#)]
fn answers_failed(w: &mut Runs, code: String) {
    match w.step_answer() {
        Answer::Begun(BeginStepResponse::Failed { error }) => {
            assert_eq!(error.code.as_deref(), Some(code.as_str()));
        }
        other => panic!("not failed: {other:?}"),
    }
}

#[then(regex = r#"^(?:the call|it) is refused as a conflict, with the hint "([^"]*)"$"#)]
fn call_refused(w: &mut Runs, hint: String) {
    match w.relabel.step.as_ref().expect("a step call") {
        Err(e) => conflict(e, &hint),
        Ok(answer) => panic!("answered {answer:?}"),
    }
}

#[then(regex = r#"^each is refused as a conflict, with the hint "([^"]*)"$"#)]
fn each_refused(w: &mut Runs, hint: String) {
    assert_eq!(w.relabel.calls.len(), 2);
    for call in &w.relabel.calls {
        conflict(call.as_ref().unwrap_err(), &hint);
    }
}

#[then(
    regex = r#"^the heartbeat is answered, and its result for that lease is a conflict, with the hint "([^"]*)"$"#
)]
fn beat_refused(w: &mut Runs, hint: String) {
    let beat = w.relabel.beat.as_ref().expect("a heartbeat");
    let [Err(e)] = beat.results.as_slice() else {
        panic!("one refused result: {beat:?}");
    };
    conflict(e, &hint);
}

#[then("the execution's completion of step 1 is accepted")]
async fn completion_accepted(w: &mut Runs) {
    w.complete_as(w.lease(), 1).await.unwrap();
}

// ---- Lists and the journal ----

#[when(
    regex = r#"^the operator lists runs with code "v1", and with code "v2" and status "queued"$"#
)]
async fn lists(w: &mut Runs) {
    for (code, status) in [("v1", None), ("v2", Some(RunStatus::Queued))] {
        let req = ListRunsRequest {
            code: Some(code.into()),
            status,
            ..ListRunsRequest::default()
        };
        let operator = w.builder().await;
        let page = w.ops().list_runs(&operator, req).await.unwrap();
        assert_eq!(page.next, None, "one page");
        w.relabel
            .listed
            .push(page.runs.iter().map(|r| r.run_id.to_string()).collect());
    }
}

#[then(regex = r#"^the first page holds the two runs on "v1" and the second the relabelled one$"#)]
fn listed(w: &mut Runs) {
    // Newest first.
    let v1 = vec![w.started[2].clone(), w.started[0].clone()];
    assert_eq!(w.relabel.listed, [v1, vec![w.started[1].clone()]]);
}

#[then(
    regex = r#"^its last entry is relabelled, from "(\w+)" to "(\w+)", with execution (\d+), by the operator$"#
)]
fn last_relabelled(w: &mut Runs, from: String, to: String, execution: u32) {
    let last = w.entries().last().expect("an entry");
    assert_eq!(
        last.kind,
        JournalKind::Relabelled {
            from,
            to,
            execution: Some(execution),
        }
    );
    assert_eq!(last.by, by(w.builder.as_ref().unwrap()));
    assert_eq!(last.at, w.clock.now(), "the time of its record");
}
