//! `explain.feature`, and FRK-042 of `relabel.feature`, on the scenario's `Runs`. "The operator" is
//! the builder's key. A next is sent as it stands: its request's JSON, field for field; a fork it
//! starts is the scenario's run from then on.

use cucumber::{given, then, when};
use ironflowx_core::{Clock, ErrorKind, Scope, Timestamp};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, CompleteStepRequest, CompleteStepResponse,
    ExplainRunRequest, Explanation, FailRunRequest, FailStepRequest, ForkRunRequest,
    ForkRunResponse, ForkSource, GetRunRequest, HeartbeatRequest, Next, OpError, Operation,
    Operations, PutFunctionRequest, RelabelRunRequest, RunStatus, StepRef,
};

use super::{Call, Runs, call, scopes};

/// What an explain scenario keeps between its steps.
#[derive(Default)]
pub struct State {
    /// What the last explanation answered.
    answer: Option<Result<Explanation, OpError>>,
    /// Each run's two explanations, asked with no time passing.
    twice: Vec<(Explanation, Explanation)>,
    /// A key with scope "read" alone.
    reader: Option<String>,
    /// The source of the scenario's run, when it is a fork.
    forked_from: Option<ForkSource>,
    /// What the fork a next suggested answered, once sent.
    forked: Option<Result<ForkRunResponse, OpError>>,
}

impl Runs {
    async fn explain_as(&self, cx: &Call, run_id: String) -> Result<Explanation, OpError> {
        let req = ExplainRunRequest { run_id };
        self.ops().explain_run(cx, req).await
    }

    /// The operator asks about `run_id`, and the answer is kept.
    pub(super) async fn ask(&mut self, run_id: String) {
        let operator = self.builder().await;
        self.explain.answer = Some(self.explain_as(&operator, run_id).await);
    }

    pub(super) fn explained(&self) -> &Explanation {
        match self.explain.answer.as_ref().expect("an explanation") {
            Ok(e) => e,
            Err(e) => panic!("the explanation was refused: {e:?}"),
        }
    }

    fn one_next(&self) -> &Next {
        let next = &self.explained().next;
        assert_eq!(next.len(), 1, "{next:?}");
        &next[0]
    }

    async fn put_code(&mut self, code: &str) {
        let req = PutFunctionRequest {
            name: "charge".into(),
            code: code.into(),
            ..PutFunctionRequest::default()
        };
        self.put_def(req).await.unwrap();
    }

    /// Sends the one next of the last explanation, as `key` holds it: the operator's when `None`.
    /// Asks first when no explanation was asked. A fork it starts is the scenario's run from then
    /// on.
    async fn send_next(&mut self, key: Option<String>) {
        if self.explain.answer.is_none() {
            self.ask(self.run_id()).await;
        }
        let cx = match key {
            Some(key) => call(&key),
            None => self.builder().await,
        };
        if self.one_next().operation == "ForkRun" {
            let req = fork_request(self.one_next());
            self.tick();
            let forked = self.ops().fork_run(&cx, req).await;
            if let Ok(fork) = &forked {
                self.run_id = Some(fork.run_id.to_string());
            }
            self.explain.forked = Some(forked);
            return;
        }
        let req = relabel_request(self.one_next());
        self.relabel_by(&cx, req).await;
    }

    /// The scenario's failed run fails at `failed_step` by the executor, or of its body, for good
    /// with code "bug", when `None`.
    async fn fail_run(&mut self, failed_step: Option<u32>) {
        self.tick();
        let req = match failed_step {
            Some(_) => FailRunRequest {
                lease: self.lease(),
                failed_step,
                ..FailRunRequest::default()
            },
            None => FailRunRequest {
                lease: self.lease(),
                failed_step: None,
                code: Some("bug".into()),
                message: Some("a bug".into()),
                final_failure: Some(true),
                retry_after_seconds: None,
            },
        };
        self.report_run(req).await;
        assert_eq!(self.run().await.status, RunStatus::Failed);
    }

    /// Steps the clock past the run's lease deadline.
    async fn lapse(&mut self) {
        let deadline = self.run().await.lease_until.expect("a lease");
        self.clock
            .step(deadline.as_millis() - self.clock.now().as_millis() + 1);
    }

    /// FRK-001's source, which completed step 1 "reserve" and failed for good, forked from step
    /// 2: the fork is the scenario's run from then on.
    async fn fork_of_frk_001(&mut self) {
        self.start().await;
        self.claim_it().await;
        self.completes(1, "reserve", b"1").await;
        self.tick();
        let req = FailRunRequest {
            lease: self.lease(),
            failed_step: None,
            code: Some("declined".into()),
            message: Some("declined for good".into()),
            final_failure: Some(true),
            retry_after_seconds: None,
        };
        self.report_run(req).await;
        self.tick();
        let operator = self.builder().await;
        let req = ForkRunRequest {
            run_id: self.run_id(),
            from_step: 2,
            code: None,
            idempotency_key: None,
        };
        let fork = self.ops().fork_run(&operator, req).await.unwrap();
        self.explain.forked_from = Some(ForkSource {
            run_id: self.run_id().parse().unwrap(),
            step: 2,
        });
        self.run_id = Some(fork.run_id.to_string());
    }

    /// The executor claims the run and begins step 1 "pay".
    async fn begin_pay(&mut self, once: bool) {
        self.claim_it().await;
        self.tick();
        let req = BeginStepRequest {
            lease: self.lease(),
            position: 1,
            name: "pay".into(),
            once,
            input: None,
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        };
        self.ops().begin_step(&self.executor(), req).await.unwrap();
    }
}

/// A `RelabelRun` next's request, read as the CLI's `--json` reads it: exactly its fields.
fn relabel_request(next: &Next) -> RelabelRunRequest {
    let rpc = Operation::RelabelRun.rpc();
    assert!(rpc.ends_with(&format!("/{}", next.operation)), "{next:?}");
    let json: serde_json::Value = serde_json::from_str(&next.request).unwrap();
    let fields = json.as_object().expect("a JSON object");
    let mut names: Vec<&str> = fields.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["code", "if_unheld", "run_id"], "the whole request");
    RelabelRunRequest {
        run_id: fields["run_id"].as_str().unwrap().into(),
        code: fields["code"].as_str().unwrap().into(),
        if_unheld: fields["if_unheld"].as_bool().unwrap(),
    }
}

/// A `ForkRun` next's request, read as the CLI's `--json` reads it: exactly its fields, each once,
/// byte for byte as the engine writes them, so a field twice, which a `Value` would read as one,
/// fails here.
fn fork_request(next: &Next) -> ForkRunRequest {
    let rpc = Operation::ForkRun.rpc();
    assert!(rpc.ends_with(&format!("/{}", next.operation)), "{next:?}");
    let json: serde_json::Value = serde_json::from_str(&next.request).unwrap();
    let fields = json.as_object().expect("a JSON object");
    let mut names: Vec<&str> = fields.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["from_step", "run_id"], "the whole request");
    let req = ForkRunRequest {
        run_id: fields["run_id"].as_str().unwrap().into(),
        from_step: u32::try_from(fields["from_step"].as_u64().unwrap()).unwrap(),
        code: None,
        idempotency_key: None,
    };
    let text = format!(
        r#"{{"run_id":"{}","from_step":{}}}"#,
        req.run_id, req.from_step
    );
    assert_eq!(next.request, text, "each field once");
    req
}

fn pay() -> Option<StepRef> {
    Some(StepRef {
        position: 1,
        name: "pay".into(),
    })
}

// ---- Givens ----

#[given(regex = r#"^the builder put "charge" with code "(\w+)"$"#)]
async fn put_code(w: &mut Runs, code: String) {
    w.put_code(&code).await;
}

#[given(regex = r#"^a run of "charge" was started, and the builder put "charge" with code "v2"$"#)]
#[given("the run of XPL-003")]
async fn xpl_003(w: &mut Runs) {
    w.start().await;
    w.put_code("v2").await;
}

#[given("the run of XPL-018")]
async fn xpl_018(w: &mut Runs) {
    w.start().await;
    w.begin_pay(false).await;
    w.lapse().await;
    w.put_code("v2").await;
}

#[given(
    regex = r#"^two runs of "charge" were started, and the executor claimed the first and began step 1 "pay"$"#
)]
async fn two_runs(w: &mut Runs) {
    w.start().await;
    let first = w.run_id();
    w.start().await;
    w.run_id = Some(first);
    w.begin_pay(false).await;
}

#[given(regex = r#"^the builder put "charge" with code "v2" and started a third run$"#)]
async fn third_run(w: &mut Runs) {
    let first = w.run_id();
    w.put_code("v2").await;
    w.start().await;
    w.run_id = Some(first);
}

#[given(regex = r#"^an execution failed step 1 "pay" with code "(\w+)", to be retried$"#)]
async fn retried(w: &mut Runs, code: String) {
    assert_eq!(code, "declined", "fail_pay's code");
    w.start().await;
    w.begin_pay(false).await;
    w.fail_pay().await;
}

#[given(
    regex = r#"^an execution failed step 1 "pay", to be retried, and the run was relabelled to "v2"$"#
)]
async fn retried_then_relabelled(w: &mut Runs) {
    retried(w, "declined".into()).await;
    w.relabel(w.run_id(), "v2", false).await;
}

#[given("the source of FRK-001, forked from step 2: the fork")]
async fn a_fork(w: &mut Runs) {
    w.fork_of_frk_001().await;
}

#[given("the source of FRK-001, forked from step 2: the fork, claimed and released")]
async fn a_fork_released(w: &mut Runs) {
    w.fork_of_frk_001().await;
    w.claim_it().await;
    w.tick();
    w.release(&w.executor(), &w.lease()).await.unwrap();
}

#[given("an execution completed the run")]
async fn completed(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.tick();
    w.end(0, None).await;
}

#[given(
    regex = r#"^runs of "charge" that are queued, in a retry delay, leased, completed and failed$"#
)]
async fn every_state(w: &mut Runs) {
    completed(w).await;
    w.start().await;
    w.begin_pay(false).await;
    let req = FailStepRequest {
        lease: w.lease(),
        position: 1,
        code: Some("declined".into()),
        message: "declined".into(),
        final_failure: true,
        retry_after_seconds: None,
    };
    w.report_step(req).await;
    let req = FailRunRequest {
        lease: w.lease(),
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    w.report_run(req).await;
    w.start().await;
    w.begin_pay(false).await;
    // Retried in a minute, so it is still in its delay when the queued run is started.
    w.start().await;
    w.begin_pay(false).await;
    w.tick();
    let req = FailStepRequest {
        lease: w.lease(),
        position: 1,
        code: Some("declined".into()),
        message: "declined".into(),
        final_failure: false,
        retry_after_seconds: Some(60),
    };
    w.ops().fail_step(&w.executor(), req).await.unwrap();
    w.start().await;
}

#[given(
    regex = r"^the operator asked for an explanation of the run, which offers RelabelRun with if_unheld$"
)]
async fn asked_offers(w: &mut Runs) {
    w.ask(w.run_id()).await;
    assert!(relabel_request(w.one_next()).if_unheld);
}

#[given("the execution's lease's deadline passed, and the operator asked for an explanation again")]
async fn lapsed_asked_again(w: &mut Runs) {
    w.lapse().await;
    w.ask(w.run_id()).await;
    assert_eq!(w.explained().reason, "lease_lapsed");
    assert!(relabel_request(w.one_next()).if_unheld);
}

#[given(
    r#"an execution completed step 1 "reserve", failed step 2 "pay" for good, and failed the run naming step 2"#
)]
#[given("the run of XPL-008")]
async fn xpl_008(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
    let begun = w.begin(&w.executor(), &w.lease(), 2, "pay").await;
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    let req = FailStepRequest {
        lease: w.lease(),
        position: 2,
        code: Some("declined".into()),
        message: "declined".into(),
        final_failure: true,
        retry_after_seconds: None,
    };
    w.report_step(req).await;
    w.fail_run(Some(2)).await;
}

#[given("the run of XPL-009")]
async fn xpl_009(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
    w.completes(2, "pay", b"2").await;
    w.release(&w.executor(), &w.lease()).await.unwrap();
    begins_charge(w).await;
}

#[given(
    regex = r#"^an execution began step 1 "pay", marked once, and its lease's deadline passed$"#
)]
async fn began_once_lapsed(w: &mut Runs) {
    w.start().await;
    w.begin_pay(true).await;
    w.lapse().await;
}

#[given(
    r#"another execution began step 1 "pay", was told "ironflowx.unknown_outcome", and failed the run naming step 1"#
)]
async fn told_unknown(w: &mut Runs) {
    let lease = w.another_execution(2).await;
    let another = w.another().await;
    w.tick();
    let req = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        once: true,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let begun = w.ops().begin_step(&another, req).await.unwrap();
    let BeginStepResponse::Failed { error } = begun else {
        panic!("an unknown outcome: {begun:?}");
    };
    assert_eq!(error.code.as_deref(), Some("ironflowx.unknown_outcome"));
    w.tick();
    let req = FailRunRequest {
        lease,
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    w.ops().fail_run(&another, req).await.unwrap();
}

#[given("the run of XPL-010")]
async fn xpl_010(w: &mut Runs) {
    began_once_lapsed(w).await;
    told_unknown(w).await;
}

#[given(
    regex = r#"^an execution completed steps 1 "reserve" and 2 "pay", then failed the run for good with code "bug"$"#
)]
#[given("the run of XPL-011")]
async fn xpl_011(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
    w.completes(2, "pay", b"2").await;
    w.fail_run(None).await;
}

#[given(regex = r#"^an execution completed step 1 "reserve" and began step 2 "pay"$"#)]
async fn reserved_began_pay(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.completes(1, "reserve", b"1").await;
    let begun = w.begin(&w.executor(), &w.lease(), 2, "pay").await;
    assert_eq!(
        begun,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
}

/// Ten claims of the run, each once its lease's deadline passed: the tenth fails it.
#[given("the run lost its lease ten times in a row")]
async fn lost_ten(w: &mut Runs) {
    let another = w.another().await;
    for lost in 1..=10 {
        w.lapse().await;
        let claim = w.claim_for(&another, &["charge@v1"], Some(10)).await;
        assert_eq!(claim.unwrap().is_some(), lost < 10, "loss {lost}");
    }
}

#[given("the run of XPL-012")]
async fn xpl_012(w: &mut Runs) {
    reserved_began_pay(w).await;
    lost_ten(w).await;
}

#[given(
    r#"an execution completed 1,000 steps and began step 1,001, which failed the run with "ironflowx.too_many_steps""#
)]
#[given("the run of XPL-019")]
async fn xpl_019(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    for p in 1..=1_000 {
        w.completes(p, "s", b"1").await;
    }
    let begun = w.begin(&w.executor(), &w.lease(), 1_001, "s").await;
    let BeginStepResponse::Ended(end) = begun else {
        panic!("the run ended: {begun:?}");
    };
    let code = end.error.and_then(|e| e.code);
    assert_eq!(code.as_deref(), Some("ironflowx.too_many_steps"));
}

/// Each step's output is its position, so a replay of the wrong step answers other bytes.
#[given(r#"an execution completed 1,000 steps, then failed the run for good with code "bug""#)]
#[given("the run of XPL-020")]
async fn xpl_020(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    for p in 1..=1_000 {
        w.completes(p, "s", p.to_string().as_bytes()).await;
    }
    w.fail_run(None).await;
}

// ---- Asking and sending ----

#[when(regex = r#"^another execution begins step 1 "reserve", then step 2 "charge"$"#)]
async fn begins_charge(w: &mut Runs) {
    let lease = w.another_execution(2).await;
    let another = w.another().await;
    let begun = w.begin(&another, &lease, 1, "reserve").await;
    let output = b"1".to_vec();
    assert_eq!(begun, BeginStepResponse::Completed { output });
    let begun = w.begin(&another, &lease, 2, "charge").await;
    assert!(matches!(begun, BeginStepResponse::Ended(_)), "{begun:?}");
}

#[when("the operator sends it and an execution of the fork begins step 1,000")]
async fn sends_and_begins_1000(w: &mut Runs) {
    w.send_next(None).await;
    w.claim_it().await;
    w.tick();
    w.begun = Some(w.begin(&w.executor(), &w.lease(), 1_000, "s").await);
}

#[when(regex = r"^the operator asks (?:for an explanation of the run|again)$")]
async fn asks(w: &mut Runs) {
    w.ask(w.run_id()).await;
}

#[when(regex = r"^the operator asks for an explanation of the (second|third) run$")]
async fn asks_of(w: &mut Runs, which: String) {
    let run = w.started[if which == "second" { 1 } else { 2 }].clone();
    w.ask(run).await;
}

#[when(
    "the first run's lease passes its deadline and the operator asks about the second run again"
)]
async fn first_lapses(w: &mut Runs) {
    w.lapse().await;
    w.ask(w.started[1].clone()).await;
}

#[when("the run is due and the operator asks again")]
#[when("the run is due and the operator asks for an explanation of it")]
async fn due_asks(w: &mut Runs) {
    w.come_due_if_ahead();
    w.ask(w.run_id()).await;
}

#[when("the operator asks for an explanation of a run that does not exist")]
async fn asks_unknown(w: &mut Runs) {
    w.ask("0190b5f0-0000-7000-8000-00000000ffff".into()).await;
}

#[when(regex = r#"^a key with scope "read" alone asks for an explanation of the run$"#)]
async fn reader_asks(w: &mut Runs) {
    let reader = w.create(scopes("read")).await;
    w.explain.answer = Some(w.explain_as(&call(&reader), w.run_id()).await);
    w.explain.reader = Some(reader);
}

#[when("the executor asks for an explanation of the run")]
async fn executor_asks(w: &mut Runs) {
    w.explain.answer = Some(w.explain_as(&w.executor(), w.run_id()).await);
}

#[when("the operator asks for an explanation of each, twice, with no time passing")]
async fn asks_each_twice(w: &mut Runs) {
    w.relabel.log = w.folded_log().await;
    let operator = w.builder().await;
    for run in w.started.clone() {
        let first = w.explain_as(&operator, run.clone()).await.unwrap();
        let second = w.explain_as(&operator, run).await.unwrap();
        w.explain.twice.push((first, second));
    }
}

#[when(regex = r"^the operator sends (?:the explanation's next, its request unchanged|that next)$")]
async fn sends(w: &mut Runs) {
    w.send_next(None).await;
}

#[when("that key sends the next")]
async fn reader_sends(w: &mut Runs) {
    let reader = w.explain.reader.clone().expect("a read-only key");
    w.send_next(Some(reader)).await;
}

#[when(regex = r#"^an executor claims the run and begins step 1 "pay", marked once$"#)]
async fn claims_once(w: &mut Runs) {
    w.begin_pay(true).await;
}

#[when("the executor sends a heartbeat for its lease, and the operator sends that next")]
async fn beats_then_sends(w: &mut Runs) {
    w.tick();
    let req = HeartbeatRequest {
        leases: vec![w.lease()],
    };
    // A renewal is to now plus the lease's length, the claim's default 60 s.
    let renewed = Timestamp::from_millis(w.clock.now().as_millis() + 60_000);
    let beat = w.ops().heartbeat(&w.executor(), req).await.unwrap();
    assert_eq!(beat.results, [Ok(renewed)]);
    w.send_next(None).await;
}

// ---- Thens ----

#[then("the reason is waiting_for_claim, since the run's due time")]
async fn waiting_since(w: &mut Runs) {
    let due = w.run().await.due_at;
    let e = w.explained();
    assert_eq!((e.reason.as_str(), e.since), ("waiting_for_claim", due));
}

#[then(regex = r#"^queued_because is (\w+), code is "(\w+)" and leased_on_label is (\d+)$"#)]
fn because_code_held(w: &mut Runs, because: String, code: String, held: u64) {
    let e = w.explained();
    assert_eq!(
        (
            e.queued_because.as_deref(),
            e.code.as_str(),
            e.leased_on_label
        ),
        (Some(because.as_str()), code.as_str(), Some(held))
    );
    assert_eq!(e.function_code, None, "{e:?}");
}

#[then("there is no next")]
fn no_next(w: &mut Runs) {
    assert_eq!(w.explained().next, []);
}

#[then(regex = r"^the reason is waiting_for_claim and leased_on_label is (\d+)$")]
fn waiting_held(w: &mut Runs, held: u64) {
    let e = w.explained();
    assert_eq!(
        (e.reason.as_str(), e.leased_on_label),
        ("waiting_for_claim", Some(held))
    );
}

#[then(regex = r"^leased_on_label is (\d+)$")]
fn leased_on_label(w: &mut Runs, held: u64) {
    assert_eq!(w.explained().leased_on_label, Some(held));
}

#[then(
    regex = r#"^the reason is (waiting_for_claim|lease_lapsed), with code "(\w+)" and function_code "(\w+)"$"#
)]
fn with_function_code(w: &mut Runs, reason: String, code: String, function_code: String) {
    let e = w.explained();
    assert_eq!(
        (
            e.reason.as_str(),
            e.code.as_str(),
            e.function_code.as_deref()
        ),
        (reason.as_str(), code.as_str(), Some(function_code.as_str()))
    );
}

#[then(
    regex = r#"^the one next is RelabelRun with the run, code "(\w+)" and if_unheld, needing scope "write"$"#
)]
fn relabel_next(w: &mut Runs, code: String) {
    let next = w.one_next();
    let req = relabel_request(next);
    assert_eq!(
        (req.run_id, req.code, req.if_unheld, next.scope),
        (w.run_id(), code.clone(), true, Scope::Write)
    );
    assert_eq!(
        next.effect,
        format!("moves the run to code label {code}, unless an execution holds it by then")
    );
}

#[then(regex = r#"^the one next is RelabelRun, needing scope "write"$"#)]
fn relabel_next_scope(w: &mut Runs) {
    let next = w.one_next();
    assert_eq!(
        (next.operation.as_str(), next.scope),
        ("RelabelRun", Scope::Write)
    );
}

#[then(
    regex = r#"^the reason is retry_delay, with step 1 "pay", attempt 1 of 10, the error "(\w+)" and the due time$"#
)]
fn retry_of_step(w: &mut Runs, code: String) {
    let e = w.explained();
    assert_eq!(
        (
            e.reason.as_str(),
            &e.step,
            e.attempt,
            e.max_attempts,
            e.due_at
        ),
        ("retry_delay", &pay(), Some(1), Some(10), w.relabel.due)
    );
    let error = e.error.as_ref().expect("the error retried");
    assert_eq!(
        (error.code.as_deref(), &error.step),
        (Some(code.as_str()), &pay())
    );
}

#[then(
    regex = r#"^the reason is retry_delay, of the body, with attempt 1 of 10, the error "(\w+)" and the due time$"#
)]
async fn retry_of_body(w: &mut Runs, code: String) {
    let due = w.run().await.due_at;
    let e = w.explained();
    assert_eq!(
        (
            e.reason.as_str(),
            &e.step,
            e.attempt,
            e.max_attempts,
            e.due_at
        ),
        ("retry_delay", &None, Some(1), Some(10), due)
    );
    let error = e.error.as_ref().expect("the error retried");
    assert_eq!(
        (error.code.as_deref(), &error.step),
        (Some(code.as_str()), &None)
    );
}

#[then(regex = r"^the reason is waiting_for_claim, and queued_because is (\w+)$")]
fn waiting_because(w: &mut Runs, because: String) {
    let e = w.explained();
    // A fork names its source and step; any other run, none.
    assert_eq!(
        (
            e.reason.as_str(),
            e.queued_because.as_deref(),
            e.forked_from
        ),
        (
            "waiting_for_claim",
            Some(because.as_str()),
            w.explain.forked_from
        )
    );
}

#[then(
    regex = r#"^the reason is leased, with execution 1, the executor's key, the lease's deadline and step 1 "pay"$"#
)]
async fn leased(w: &mut Runs) {
    // The begin renewed the claim's lease: the run's deadline is the latest.
    let deadline = w.run().await.lease_until.expect("a lease");
    let executor = super::relabel::by(w.executor.as_ref().expect("an executor"));
    let e = w.explained();
    assert_eq!(
        (
            e.reason.as_str(),
            e.execution,
            &e.held_by,
            e.lease_until,
            &e.step
        ),
        ("leased", Some(1), &Some(executor), Some(deadline), &pay())
    );
}

#[then(
    regex = r#"^the reason is lease_lapsed, with the deadline, the time a claim may take it, lost_leases 0 of 10 and step 1 "pay"$"#
)]
async fn lapsed(w: &mut Runs) {
    let deadline = w.run().await.lease_until.expect("a lease");
    let e = w.explained();
    assert_eq!(
        (e.reason.as_str(), e.lease_until, e.claimable_at),
        ("lease_lapsed", Some(deadline), Some(deadline))
    );
    assert_eq!(
        (e.lost_leases, e.max_lost_leases, e.leased_on_label, &e.step),
        (Some(0), Some(10), Some(0), &pay())
    );
}

#[then("the run still reads as running")]
async fn still_running(w: &mut Runs) {
    assert_eq!(w.run().await.status, RunStatus::Running);
}

#[then("the reason is completed, with the time it ended")]
async fn completed_at(w: &mut Runs) {
    let ended = w.run().await.ended_at.expect("an end time");
    let e = w.explained();
    assert_eq!(
        (e.reason.as_str(), e.ended_at, e.execution),
        ("completed", Some(ended), Some(1))
    );
}

#[then("the two answers for each run are the same")]
async fn same_twice(w: &mut Runs) {
    let reasons: Vec<&str> = w
        .explain
        .twice
        .iter()
        .map(|(e, _)| e.reason.as_str())
        .collect();
    assert_eq!(
        reasons,
        [
            "completed",
            "failed",
            "leased",
            "retry_delay",
            "waiting_for_claim"
        ]
    );
    for (first, second) in &w.explain.twice {
        assert_eq!(first, second);
    }
    // The failed run's facts: when it ended, its error and step 1 "pay", the execution that
    // failed it, and the fork from that step.
    let failed = &w.explain.twice[1].0;
    let bootstrap = call(w.bootstrap.as_ref().expect("the bootstrap key"));
    let req = GetRunRequest {
        run_id: failed.run_id.to_string(),
        ..GetRunRequest::default()
    };
    let run = w.ops().get_run(&bootstrap, req).await.unwrap();
    let error = failed.error.as_ref().expect("an error");
    let step = error.step.as_ref().expect("a step");
    assert_eq!(
        (error.code.as_deref(), step.position, step.name.as_str()),
        (Some("declined"), 1, "pay")
    );
    assert_eq!(
        (failed.ended_at, &failed.error, failed.execution),
        (run.ended_at, &run.error, Some(1))
    );
    let [next] = failed.next.as_slice() else {
        panic!("one next: {:?}", failed.next);
    };
    let req = fork_request(next);
    assert_eq!((req.run_id, req.from_step), (failed.run_id.to_string(), 1));
    assert!(failed.ended_at.is_some(), "{failed:?}");
}

#[then(regex = r"^the explanation is refused as (permission denied|not found)$")]
fn explanation_refused(w: &mut Runs, kind: String) {
    let kind = match kind.as_str() {
        "permission denied" => ErrorKind::PermissionDenied,
        _ => ErrorKind::NotFound,
    };
    match w.explain.answer.as_ref().expect("an explanation") {
        Err(e) => assert_eq!(e.kind, kind, "{e:?}"),
        Ok(e) => panic!("explained: {e:?}"),
    }
}

#[then("the engine accepts it")]
fn accepted(w: &mut Runs) {
    match &w.explain.forked {
        Some(Ok(fork)) => assert!(!fork.duplicate, "{fork:?}"),
        Some(Err(e)) => panic!("the fork was refused: {e:?}"),
        None => assert!(w.relabelled().changed),
    }
}

#[then(regex = r#"^the reason is failed, with the run's error and step 2 "pay"$"#)]
async fn failed_at_pay(w: &mut Runs) {
    let run = w.run().await;
    let e = w.explained();
    assert_eq!(
        (e.reason.as_str(), e.status, e.ended_at, e.execution),
        ("failed", RunStatus::Failed, run.ended_at, Some(1))
    );
    let error = e.error.as_ref().expect("an error");
    let step = Some(StepRef {
        position: 2,
        name: "pay".into(),
    });
    assert_eq!((&e.error, &error.step), (&run.error, &step));
    assert_eq!(error.code.as_deref(), Some("declined"));
}

#[then(regex = r#"^the reason is failed, with code "([^"]+)"(?:( and no step)| and step (\d+))?$"#)]
async fn failed_with(w: &mut Runs, code: String, no_step: String, position: String) {
    let run = w.run().await;
    let e = w.explained();
    assert_eq!((e.reason.as_str(), &e.error), ("failed", &run.error));
    let error = e.error.as_ref().expect("an error");
    assert_eq!(error.code.as_deref(), Some(code.as_str()));
    if !no_step.is_empty() {
        assert_eq!(error.step, None);
    }
    if !position.is_empty() {
        let at = error.step.as_ref().map(|s| s.position);
        assert_eq!(at, Some(position.parse().unwrap()));
    }
}

#[then(
    regex = r#"^the one next is ForkRun with the run and from_step (\d+), needing scope "write"$"#
)]
fn fork_next_of_the_run(w: &mut Runs, from_step: u32) {
    let next = w.one_next();
    let req = fork_request(next);
    assert_eq!(
        (req.run_id, req.from_step, next.scope),
        (w.run_id(), from_step, Scope::Write)
    );
    assert_eq!(
        next.effect,
        format!(
            "makes a new run from step {from_step}, on the function's code label, with this \
             run's input and its outcome of step 1"
        )
    );
}

#[then(regex = r"^the one next is ForkRun with from_step (\d+)$")]
#[then(regex = r"^the one next is ForkRun from step (\d+)$")]
fn fork_next(w: &mut Runs, from_step: u32) {
    let next = w.one_next();
    let req = fork_request(next);
    assert_eq!(
        (req.run_id, req.from_step, next.scope),
        (w.run_id(), from_step, Scope::Write)
    );
}

#[then(regex = r#"^its effect says that it begins the once step "(\w+)" again$"#)]
fn begins_once_again(w: &mut Runs, name: String) {
    let next = w.one_next();
    let from_step = fork_request(next).from_step;
    let again = format!(", and begins the once step {from_step} \"{name}\" again");
    assert!(next.effect.ends_with(&again), "{next:?}");
}

#[then(regex = r#"^the one next is ForkRun, needing scope "write"$"#)]
fn fork_next_scope(w: &mut Runs) {
    let next = w.one_next();
    let req = fork_request(next);
    assert_eq!(
        (req.run_id, req.from_step, next.scope),
        (w.run_id(), 2, Scope::Write)
    );
}

/// The fork a read-only key sent is refused as permission denied.
#[then("the fork is refused as permission denied")]
async fn fork_refused(w: &mut Runs) {
    match w.explain.forked.as_ref().expect("a fork") {
        Err(e) => assert_eq!(e.kind, ErrorKind::PermissionDenied, "{e:?}"),
        Ok(fork) => panic!("forked: {fork:?}"),
    }
    assert_eq!(w.run().await.status, RunStatus::Failed);
}

#[then("the engine answers completed, with the source's output")]
fn answers_source_output(w: &mut Runs) {
    let begun = w.begun.as_ref().expect("a begin");
    let output = b"1000".to_vec();
    assert_eq!(begun, &BeginStepResponse::Completed { output });
}

#[then("explaining the run it changed or made gives the reason waiting_for_claim")]
async fn then_waiting(w: &mut Runs) {
    w.ask(w.run_id()).await;
    assert_eq!(w.explained().reason, "waiting_for_claim");
}

#[then(regex = r#"^the run reads as queued, on "(\w+)"$"#)]
async fn queued_on(w: &mut Runs, code: String) {
    let run = w.run().await;
    assert_eq!((run.status, run.code), (RunStatus::Queued, code));
}

#[then("the run is as it was, and the execution's completion of step 1 is accepted")]
async fn as_it_was_and_completes(w: &mut Runs) {
    // As it read before the refused relabel, not after it.
    assert_eq!(Some(w.run().await), w.relabel.before);
    w.tick();
    let output = b"{\"paid\": true}".to_vec();
    let req = CompleteStepRequest {
        lease: w.lease(),
        position: 1,
        output: Some(output.clone()),
    };
    let answer = w.ops().complete_step(&w.executor(), req).await;
    assert_eq!(answer, Ok(CompleteStepResponse::Completed { output }));
}
