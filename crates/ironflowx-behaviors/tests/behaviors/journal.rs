//! The steps of `journal.feature`, on the scenario's `Runs`. "The operator" is the builder's key,
//! which holds `read` and `write`.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use ironflowx_core::{Clock as _, ErrorKind, RunId};
use ironflowx_execution as execution;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, CompleteRunRequest, CompleteStepRequest,
    FailRunRequest, FailRunResponse, FailStepRequest, FailStepResponse, GetRunJournalRequest,
    GetRunRequest, HeartbeatRequest, JournalEntry, JournalKind, OpError, Operations,
    PutFunctionRequest, Run, RunError, RunJournal, RunStatus, StartRunRequest, StepRef,
    WhoamiRequest,
};

use std::num::NonZeroU32;
use std::time::Duration;

use super::{Runs, SOONER_THAN_A_READING, call, scopes};

impl Runs {
    /// The run's whole journal as the operator reads it, following `next` to the last page.
    async fn journal_of(&mut self, run_id: String) -> Result<RunJournal, OpError> {
        let mut whole = RunJournal {
            entries: Vec::new(),
            next: None,
        };
        let mut cursor = None;
        loop {
            let page = self.page_of(run_id.clone(), None, None, cursor).await?;
            whole.entries.extend(page.entries);
            match page.next {
                Some(next) => cursor = Some(next),
                None => return Ok(whole),
            }
        }
    }

    /// A page of the run's journal as the operator reads it.
    async fn page_of(
        &mut self,
        run_id: String,
        position: Option<u32>,
        limit: Option<u32>,
        cursor: Option<String>,
    ) -> Result<RunJournal, OpError> {
        let operator = self.builder().await;
        let req = GetRunJournalRequest {
            run_id,
            position,
            limit: limit.map(|l| NonZeroU32::new(l).unwrap()),
            cursor,
        };
        self.ops().get_run_journal(&operator, req).await
    }

    /// Reads a page of the scenario's run's journal: the read, and its next cursor.
    async fn read_page(
        &mut self,
        position: Option<u32>,
        limit: Option<u32>,
        cursor: Option<String>,
    ) {
        let run_id = self.run_id.clone().expect("a run");
        if cursor.is_none() {
            self.paged.clear();
        }
        let page = self.page_of(run_id, position, limit, cursor).await;
        self.next = page.as_ref().ok().and_then(|p| p.next.clone());
        if let Ok(page) = &page {
            self.paged.extend(page.entries.iter().cloned());
        }
        self.journal = Some(page);
    }

    fn numbers(&self) -> Vec<u32> {
        self.entries().iter().map(|e| e.number).collect()
    }

    pub(super) async fn read_journal(&mut self) -> RunJournal {
        let run_id = self.run_id.clone().expect("a run");
        let journal = self.journal_of(run_id).await;
        self.journal = Some(journal.clone());
        journal.unwrap()
    }

    pub(super) fn entries(&self) -> &[JournalEntry] {
        let read = self.journal.as_ref().expect("a journal read");
        &read.as_ref().expect("the read succeeded").entries
    }

    async fn run_as_operator(&mut self, run_id: String) -> Run {
        let operator = self.builder().await;
        self.ops()
            .get_run(
                &operator,
                GetRunRequest {
                    run_id,
                    ..GetRunRequest::default()
                },
            )
            .await
            .unwrap()
    }

    /// The executor begins step `position` "`name`" with `input`, which must run.
    async fn begin_with(&self, position: u32, name: &str, input: Option<&[u8]>) {
        let req = BeginStepRequest {
            lease: self.lease(),
            position,
            name: name.into(),
            once: false,
            input: input.map(<[u8]>::to_vec),
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        };
        let begun = self.ops().begin_step(&self.executor(), req).await.unwrap();
        assert!(matches!(begun, BeginStepResponse::Run { .. }), "{begun:?}");
    }

    async fn complete_with(&self, position: u32, output: &[u8]) {
        let req = CompleteStepRequest {
            lease: self.lease(),
            position,
            output: Some(output.to_vec()),
        };
        self.ops()
            .complete_step(&self.executor(), req)
            .await
            .unwrap();
    }

    async fn finish(&self, steps: u32, output: Option<&[u8]>) {
        let req = CompleteRunRequest {
            lease: self.lease(),
            steps,
            output: output.map(<[u8]>::to_vec),
        };
        self.ops()
            .complete_run(&self.executor(), req)
            .await
            .unwrap();
    }

    async fn fail(&mut self, position: u32, code: &str, final_failure: bool) -> FailStepResponse {
        let message = format!("{code} failed");
        self.fail_saying(position, code, &message, final_failure)
            .await
    }

    async fn fail_saying(
        &mut self,
        position: u32,
        code: &str,
        message: &str,
        final_failure: bool,
    ) -> FailStepResponse {
        let req = FailStepRequest {
            lease: self.lease(),
            position,
            code: Some(code.into()),
            message: message.into(),
            final_failure,
            retry_after_seconds: None,
        };
        self.report_step(req).await;
        self.step_failure.clone().expect("the failure was taken")
    }

    /// The `by` a call's entries carry.
    async fn emitter(&self, cx: &Call) -> String {
        let me = self.ops().whoami(cx, WhoamiRequest {}).await.unwrap();
        format!("key:{}", me.key_id.expect("a key's call"))
    }
}

/// A journal's entries as execution rules take them: what the wire carries, back.
fn rules_entry(e: &JournalEntry) -> execution::JournalEntry {
    use execution::JournalKind as K;
    let error = |e: &RunError| execution::RunError {
        code: e.code.clone(),
        message: e.message.clone(),
        step: e.step.as_ref().map(|s| execution::StepRef {
            position: s.position,
            name: s.name.clone(),
        }),
    };
    let kind = match &e.kind {
        JournalKind::ForkTo { run, step } => K::ForkTo {
            run: *run,
            step: *step,
        },
        JournalKind::ForkFrom {
            function,
            code,
            input,
            event_id,
            source,
            deadline,
        } => K::ForkFrom {
            function: function.clone(),
            code: code.clone(),
            deadline: *deadline,
            source: execution::ForkSource {
                run_id: source.run_id,
                step: source.step,
            },
            origin: match event_id {
                Some(id) => execution::Origin::Event(*id),
                None => execution::Origin::Input(input.clone().unwrap()),
            },
        },
        JournalKind::Carried {
            position,
            name,
            once,
            input,
            output,
            error: e,
            origin,
        } => K::Carried {
            position: *position,
            name: name.clone(),
            once: *once,
            input: input.clone(),
            output: output.clone(),
            error: e.as_ref().map(error),
            origin: *origin,
        },
        JournalKind::Created {
            function,
            code,
            input,
            event_id,
            deadline,
        } => K::Created {
            function: function.clone(),
            code: code.clone(),
            deadline: *deadline,
            origin: match (input, event_id) {
                (Some(input), None) => execution::Origin::Input(input.clone()),
                (None, Some(id)) => execution::Origin::Event(*id),
                other => panic!("one origin: {other:?}"),
            },
        },
        JournalKind::Claimed {
            execution,
            lease_until,
            lost_leases,
        } => K::Claimed {
            execution: *execution,
            lease_until: *lease_until,
            lost_leases: *lost_leases,
        },
        JournalKind::Released { execution, due_at } => K::Released {
            execution: *execution,
            due_at: *due_at,
        },
        JournalKind::Relabelled {
            from,
            to,
            execution,
        } => K::Relabelled {
            from: from.clone(),
            to: to.clone(),
            execution: *execution,
        },
        JournalKind::StepBegan {
            execution,
            position,
            name,
            once,
            input,
            sleep_until,
            deadline,
        } => K::StepBegan {
            execution: *execution,
            position: *position,
            name: name.clone(),
            once: *once,
            input: input.clone(),
            sleep_until: *sleep_until,
            deadline: *deadline,
        },
        JournalKind::StepCompleted {
            execution,
            position,
            output,
        } => K::StepCompleted {
            execution: *execution,
            position: *position,
            output: output.clone(),
        },
        JournalKind::StepFailed {
            execution,
            position,
            error: e,
            attempt,
            due_at,
        } => K::StepFailed {
            execution: *execution,
            position: *position,
            error: error(e),
            attempt: *attempt,
            due_at: *due_at,
        },
        JournalKind::BodyFailed {
            execution,
            error: e,
            attempt,
            due_at,
        } => K::BodyFailed {
            execution: *execution,
            error: error(e),
            attempt: *attempt,
            due_at: *due_at,
        },
        JournalKind::Completed { execution, output } => K::Completed {
            execution: *execution,
            output: output.clone(),
        },
        JournalKind::Failed {
            execution,
            error: e,
            lost_leases,
            body_failures,
        } => K::Failed {
            execution: *execution,
            error: error(e),
            lost_leases: *lost_leases,
            body_failures: *body_failures,
        },
    };
    execution::JournalEntry {
        number: e.number,
        at: e.at,
        by: e.by.clone(),
        kind,
    }
}

/// The run `entries` replay to, as `GetRun` shows a run.
pub(crate) fn replayed(run_id: RunId, entries: &[JournalEntry]) -> Run {
    let r = execution::replay(run_id, entries.iter().map(rules_entry))
        .expect("a journal begins with its creation");
    let (event_id, input) = match r.origin {
        execution::Origin::Event(id) => (Some(id), None),
        execution::Origin::Input(input) => (None, Some(input)),
    };
    Run {
        run_id: r.id,
        forked_from: r.forked_from.map(|f| ironflowx_proto::ForkSource {
            run_id: f.run_id,
            step: f.step,
        }),
        function: r.function,
        code: r.code,
        status: match r.status {
            execution::Status::Queued => RunStatus::Queued,
            execution::Status::Running => RunStatus::Running,
            execution::Status::Completed => RunStatus::Completed,
            execution::Status::Failed => RunStatus::Failed,
        },
        input,
        created_at: r.created_at,
        created_by: r.created_by,
        due_at: r.due_at,
        execution: r.execution,
        lease_until: r.lease_until,
        steps: r.steps,
        step: r.step,
        lost_leases: r.lost_leases,
        body_failures: r.body_failures,
        deadline: r.deadline,
        step_deadline: r.step_deadline,
        output: r.output,
        error: r.error.map(|e| RunError {
            code: e.code,
            message: e.message,
            step: e.step.map(|s| StepRef {
                position: s.position,
                name: s.name,
            }),
        }),
        ended_at: r.ended_at,
        event_id,
        journal_length: r.journal_length,
    }
}

fn kind_name(kind: &JournalKind) -> &'static str {
    match kind {
        JournalKind::ForkTo { .. } | JournalKind::ForkFrom { .. } => "forked",
        JournalKind::Carried { .. } => "carried",
        JournalKind::Created { .. } => "created",
        JournalKind::Claimed { .. } => "claimed",
        JournalKind::Released { .. } => "released",
        JournalKind::Relabelled { .. } => "relabelled",
        JournalKind::StepBegan { .. } => "step_began",
        JournalKind::StepCompleted { .. } => "step_completed",
        JournalKind::StepFailed { .. } => "step_failed",
        JournalKind::BodyFailed { .. } => "body_failed",
        JournalKind::Completed { .. } => "completed",
        JournalKind::Failed { .. } => "failed",
    }
}

#[given(regex = r#"^an operator with scopes "read" and "write"$"#)]
async fn operator(w: &mut Runs) {
    w.builder().await;
}

#[given(regex = r#"^a run of "charge" was started by the operator$"#)]
async fn started_by_operator(w: &mut Runs) {
    w.start().await;
}

#[given(
    regex = r#"^an execution completed step 1 "reserve" with output (\{.*\}) and completed the run with output (\{.*\})$"#
)]
async fn completed_with_outputs(w: &mut Runs, step_output: String, output: String) {
    w.claim_it().await;
    w.begin_with(1, "reserve", None).await;
    w.complete_with(1, step_output.as_bytes()).await;
    w.finish(1, Some(output.as_bytes())).await;
}

#[when(regex = r"^the operator reads the run's journal$")]
#[given(regex = r"^the operator read the run's journal$")]
async fn reads(w: &mut Runs) {
    w.read_journal().await;
}

#[then("its entries are, in order:")]
async fn entries_in_order(w: &mut Runs, step: &Step) {
    let operator = w.builder().await;
    let operator = w.emitter(&operator).await;
    let executor = w.emitter(&w.executor()).await;
    let key_of = |text: &str| match text {
        "the operator" => operator.clone(),
        "the executor" => executor.clone(),
        other => panic!("who is {other:?}"),
    };
    let table = step.table.as_ref().expect("a table");
    let want: Vec<(u32, String, String)> = table.rows[1..]
        .iter()
        .map(|row| (row[0].parse().unwrap(), row[1].clone(), key_of(&row[2])))
        .collect();
    let got: Vec<(u32, String, String)> = w
        .entries()
        .iter()
        .map(|e| (e.number, kind_name(&e.kind).to_owned(), e.by.to_string()))
        .collect();
    assert_eq!(got, want);
}

#[then("every entry has the time of its record")]
async fn times(w: &mut Runs) {
    // Nothing moved the clock: every record of this scenario has its reading.
    let now = w.clock.now();
    for e in w.entries() {
        assert_eq!(e.at, now, "{e:?}");
    }
    let run = w.run().await;
    assert_eq!(w.entries()[0].at, run.created_at);
    assert_eq!(Some(w.entries().last().unwrap().at), run.ended_at);
}

#[then("replaying the entries gives the run as the operator gets it")]
async fn replays(w: &mut Runs) {
    let journal = w.read_journal().await;
    let run_id = w.run_id.clone().unwrap();
    let run = w.run_as_operator(run_id).await;
    let replayed = replayed(run.run_id, &journal.entries);
    let deadline = |r: Run| Run {
        lease_until: None,
        ..r
    };
    assert_eq!(deadline(replayed), deadline(run));
}

#[then("replaying the pages read gives the run as the operator gets it")]
async fn replays_pages(w: &mut Runs) {
    let run_id = w.run_id.clone().unwrap();
    let run = w.run_as_operator(run_id).await;
    let replayed = replayed(run.run_id, &w.paged);
    let deadline = |r: Run| Run {
        lease_until: None,
        ..r
    };
    assert_eq!(deadline(replayed), deadline(run));
}

#[when("the operator reads the first page of the run's journal")]
async fn reads_first_page(w: &mut Runs) {
    w.read_page(None, None, None).await;
}

#[given(regex = r#"^an execution began step 1 "reserve" with input (\{.*\})$"#)]
async fn began_with_input(w: &mut Runs, input: String) {
    w.start().await;
    w.claim_it().await;
    w.begin_with(1, "reserve", Some(input.as_bytes())).await;
    w.journal_bytes.0 = Some(input.into_bytes());
}

#[given(regex = r"^it completed the step with output (\{.*\})$")]
async fn completed_the_step(w: &mut Runs, output: String) {
    w.complete_with(1, output.as_bytes()).await;
    w.journal_bytes.1 = Some(output.into_bytes());
}

#[then("the step_began entry has that input, byte for byte")]
async fn began_input(w: &mut Runs) {
    let input = w.entries().iter().find_map(|e| match &e.kind {
        JournalKind::StepBegan { input, .. } => Some(input.clone()),
        _ => None,
    });
    assert_eq!(input, Some(w.journal_bytes.0.clone()));
}

#[then("the step_completed entry has that output, byte for byte")]
async fn completed_output(w: &mut Runs) {
    let output = w.entries().iter().find_map(|e| match &e.kind {
        JournalKind::StepCompleted { output, .. } => Some(output.clone()),
        _ => None,
    });
    assert_eq!(output, w.journal_bytes.1.clone());
}

#[given(regex = r#"^an execution began step 1 "pay" and its lease's deadline passed$"#)]
async fn lease_passed(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.begin_with(1, "pay", None).await;
    let deadline = w.run().await.lease_until.expect("a lease");
    w.clock
        .step(deadline.as_millis() - w.clock.now().as_millis() + 1);
}

#[when("another executor claims the run")]
async fn another_claims_the_run(w: &mut Runs) {
    w.another_execution(2).await;
}

#[then(
    regex = r"^the journal's last entry is claimed, with execution 2, lost_lease true and lost_leases 1$"
)]
async fn last_is_lost_lease_claim(w: &mut Runs) {
    let journal = w.read_journal().await;
    let run = w.run().await;
    let last = &journal.entries.last().unwrap().kind;
    let want = JournalKind::Claimed {
        execution: 2,
        lease_until: run.lease_until.unwrap(),
        lost_leases: Some(1),
    };
    assert_eq!(last, &want);
}

#[then("its last entry is released, with execution 1 and the time the run is due")]
async fn last_is_release(w: &mut Runs) {
    let due_at = w.run().await.due_at.expect("a released run is due");
    let last = &w.entries().last().unwrap().kind;
    assert_eq!(
        last,
        &JournalKind::Released {
            execution: 1,
            due_at
        }
    );
}

#[when(regex = r"^the executor sends 5 heartbeats for its lease$")]
async fn heartbeats(w: &mut Runs) {
    w.before = Some(w.run().await);
    for _ in 0..5 {
        w.clock.step(1_000);
        let req = HeartbeatRequest {
            leases: vec![w.lease()],
        };
        let beat = w.ops().heartbeat(&w.executor(), req).await.unwrap();
        assert!(beat.results.iter().all(Result::is_ok), "{beat:?}");
    }
}

#[then("the journal is as it was")]
async fn journal_as_it_was(w: &mut Runs) {
    let before = w.journal.clone().expect("a journal read").unwrap();
    assert_eq!(w.read_journal().await, before);
}

#[then("the run reads with a later lease deadline")]
async fn later_deadline(w: &mut Runs) {
    let before = w.before.clone().unwrap().lease_until.unwrap();
    let after = w.run().await.lease_until.unwrap();
    assert!(after > before, "{before:?} -> {after:?}");
}

#[then("it holds one entry, created, with the run's input")]
async fn one_created(w: &mut Runs) {
    let run = w.run().await;
    let created = JournalKind::Created {
        function: "charge".into(),
        code: "v1".into(),
        input: run.input,
        event_id: None,
        deadline: run.deadline,
    };
    let kinds: Vec<_> = w.entries().iter().map(|e| &e.kind).collect();
    assert_eq!(kinds, [&created]);
}

#[given(regex = r#"^an execution failed step 1 "pay" for good with code "declined"$"#)]
async fn failed_for_good(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.begin_with(1, "pay", None).await;
    let failed = w.fail(1, "declined", true).await;
    assert!(
        matches!(failed, FailStepResponse::Failed { .. }),
        "{failed:?}"
    );
}

#[given(regex = r"^it failed the run naming step 1$")]
async fn failed_naming(w: &mut Runs) {
    let req = FailRunRequest {
        lease: w.lease(),
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    w.ops().fail_run(&w.executor(), req).await.unwrap();
}

#[then(
    regex = r#"^its last two entries are step_failed, final, and failed, both with code "declined"$"#
)]
async fn last_two_failed(w: &mut Runs) {
    let error = RunError {
        code: Some("declined".into()),
        message: "declined failed".into(),
        step: Some(StepRef {
            position: 1,
            name: "pay".into(),
        }),
    };
    let entries = w.entries();
    let last_two: Vec<_> = entries[entries.len() - 2..]
        .iter()
        .map(|e| &e.kind)
        .collect();
    let want = [
        &JournalKind::StepFailed {
            execution: 1,
            position: 1,
            error: error.clone(),
            attempt: 1,
            due_at: None,
        },
        &JournalKind::Failed {
            execution: 1,
            error,
            lost_leases: None,
            body_failures: 0,
        },
    ];
    assert_eq!(last_two, want);
}

#[given(regex = r#"^function "plain" with code "v1", put with a name, a label and nothing else$"#)]
async fn plain(w: &mut Runs) {
    let req = PutFunctionRequest {
        name: "plain".into(),
        code: "v1".into(),
        ..PutFunctionRequest::default()
    };
    w.put_def(req).await.unwrap();
}

#[given(regex = r#"^an execution of "plain" completed one step and the run$"#)]
async fn plain_completed(w: &mut Runs) {
    let builder = w.builder().await;
    let req = StartRunRequest {
        function: "plain".into(),
        ..StartRunRequest::default()
    };
    let started = w.ops().start_run(&builder, req).await.unwrap();
    w.run_id = Some(started.run_id.to_string());
    let claim = w.claim(&w.executor(), &["plain@v1"]).await.unwrap();
    w.lease = Some(claim.expect("the run is due").lease.to_string());
    w.begin_with(1, "only", None).await;
    w.complete_with(1, b"1").await;
    w.finish(1, None).await;
}

#[when(regex = r"^the operator reads that run's journal$")]
async fn reads_that(w: &mut Runs) {
    w.read_journal().await;
}

#[then(regex = r"^it holds the run's five entries$")]
async fn five(w: &mut Runs) {
    let kinds: Vec<_> = w.entries().iter().map(|e| kind_name(&e.kind)).collect();
    assert_eq!(
        kinds,
        [
            "created",
            "claimed",
            "step_began",
            "step_completed",
            "completed"
        ]
    );
}

#[given(
    regex = r#"^an execution completed step 1 "reserve", then failed step 2 "pay" and was retried, then completed step 2 and the run$"#
)]
async fn retried_then_completed(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.begin_with(1, "reserve", None).await;
    w.complete_with(1, b"1").await;
    w.begin_with(2, "pay", None).await;
    let retry = w.fail(2, "declined", false).await;
    assert!(matches!(retry, FailStepResponse::Retry { .. }), "{retry:?}");
    w.retry_claimed().await;
    let replayed = w.begin(&w.executor(), &w.lease(), 1, "reserve").await;
    assert!(
        matches!(replayed, BeginStepResponse::Completed { .. }),
        "{replayed:?}"
    );
    w.begin_with(2, "pay", None).await;
    w.complete_with(2, b"2").await;
    w.finish(2, None).await;
}

#[when(regex = r"^the operator replays the journal's entries up to the retry$")]
async fn replays_up_to_retry(w: &mut Runs) {
    let journal = w.read_journal().await;
    let retry = journal
        .entries
        .iter()
        .position(|e| {
            matches!(
                e.kind,
                JournalKind::StepFailed {
                    due_at: Some(_),
                    ..
                }
            )
        })
        .expect("a retried failure");
    let run_id = w.run_id.as_ref().unwrap().parse().unwrap();
    w.before = Some(replayed(run_id, &journal.entries[..=retry]));
}

#[then(regex = r"^they give a queued run with 2 steps, step 2 open, and one failure of step 2$")]
async fn queued_with_open_step(w: &mut Runs) {
    let run = w.before.clone().unwrap();
    let error = run.error.clone().expect("the failure");
    assert_eq!(
        (run.status, run.steps, run.step.as_deref(), error.step),
        (
            RunStatus::Queued,
            2,
            Some("pay"),
            Some(StepRef {
                position: 2,
                name: "pay".into()
            })
        )
    );
    let failures = w
        .entries()
        .iter()
        .filter(|e| matches!(e.kind, JournalKind::StepFailed { position: 2, .. }));
    assert_eq!(failures.count(), 1);
}

#[given(
    regex = r#"^three runs of "charge", one completed, one failed and one queued for a retry$"#
)]
async fn three_runs(w: &mut Runs) {
    for end in 0..3 {
        w.start().await;
        w.claim_it().await;
        w.begin_with(1, "pay", None).await;
        match end {
            0 => {
                w.complete_with(1, b"1").await;
                w.finish(1, None).await;
            }
            1 => {
                w.fail(1, "declined", true).await;
                failed_naming(w).await;
            }
            _ => {
                w.fail(1, "declined", false).await;
            }
        }
    }
}

#[given(regex = r"^the operator read each run's journal$")]
async fn read_each(w: &mut Runs) {
    for run in w.started.clone() {
        let journal = w.journal_of(run).await.unwrap();
        w.journals.push(journal);
    }
}

#[when(regex = r"^the engine is closed, its read store is deleted, and it is opened again$")]
pub(super) async fn rebuilt(w: &mut Runs) {
    assert!(!w.remote, "a restart is @local");
    w.ops.take().expect("an engine").close().await;
    let dir = w.dir.path().to_owned();
    super::aside("the removal of the read store", move || {
        let stores = read_stores(&dir);
        assert!(!stores.is_empty(), "a read store");
        for db in stores {
            std::fs::remove_file(db).unwrap();
        }
    })
    .await;
    super::open_again(w).await;
}

#[then(regex = r"^each run's journal is as it was, entry for entry$")]
async fn each_as_it_was(w: &mut Runs) {
    let before = w.journals.clone();
    assert_eq!(before.len(), 3);
    for (run, journal) in w.started.clone().into_iter().zip(before) {
        assert_eq!(w.journal_of(run).await.unwrap(), journal);
    }
}

#[when(regex = r"^the executor reads the run's journal$")]
async fn executor_reads(w: &mut Runs) {
    let req = GetRunJournalRequest {
        run_id: w.run_id.clone().unwrap(),
        ..GetRunJournalRequest::default()
    };
    let read = w.ops().get_run_journal(&w.executor(), req).await;
    w.journal = Some(read);
}

#[when(regex = r#"^a key with scope "read" alone reads the run's journal$"#)]
async fn reader_reads(w: &mut Runs) {
    let reader = call(&w.create(scopes("read")).await);
    let req = GetRunJournalRequest {
        run_id: w.run_id.clone().unwrap(),
        ..GetRunJournalRequest::default()
    };
    let read = w.ops().get_run_journal(&reader, req).await;
    w.journal = Some(read);
}

#[then(regex = r"^the read is refused as (permission denied|not found|invalid)$")]
async fn read_refused(w: &mut Runs, kind: String) {
    let kind = match kind.as_str() {
        "permission denied" => ErrorKind::PermissionDenied,
        "invalid" => ErrorKind::Invalid,
        _ => ErrorKind::NotFound,
    };
    let read = w.journal.as_ref().expect("a journal read");
    assert_eq!(read.as_ref().map_err(|e| e.kind), Err(kind), "{read:?}");
}

#[then(regex = r"^it holds one entry$")]
async fn holds_one(w: &mut Runs) {
    assert_eq!(w.entries().len(), 1);
}

#[when(regex = r"^the operator reads the journal of a run that does not exist$")]
async fn reads_missing(w: &mut Runs) {
    let missing = "0190b5f0-0000-7000-8000-000000000999".to_owned();
    w.journal = Some(w.journal_of(missing).await);
}

// ---- By position, and by page (#325) ----

#[given(regex = r#"^"charge" was put with max_attempts (\d+)$"#)]
async fn put_attempts(w: &mut Runs, attempts: u32) {
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        max_attempts: Some(attempts),
        ..PutFunctionRequest::default()
    };
    w.put_def(req).await.unwrap();
}

#[given(
    regex = r#"^(\d+) executions each failed step 1 "pay" with code "declined" and a message that names its number$"#
)]
async fn failed_each_retried(w: &mut Runs, executions: u32) {
    w.start().await;
    w.claim_it().await;
    for n in 1..=executions {
        if n > 1 {
            w.retry_claimed().await;
        }
        w.begin_with(1, "pay", None).await;
        let message = format!("declined, attempt {n}");
        let req = FailStepRequest {
            lease: w.lease(),
            position: 1,
            code: Some("declined".into()),
            message: message.clone(),
            final_failure: false,
            retry_after_seconds: None,
        };
        w.report_step(req).await;
        // The last attempt's failure is the step's outcome, though reported as retryable.
        match w.step_failure.clone() {
            Some(FailStepResponse::Retry { .. }) if n < executions => {}
            Some(FailStepResponse::Failed { error }) if n == executions => {
                let recorded = RunError {
                    code: Some("declined".into()),
                    message,
                    step: Some(StepRef {
                        position: 1,
                        name: "pay".into(),
                    }),
                };
                assert_eq!(error, recorded);
            }
            other => panic!("execution {n} of {executions} answered {other:?}"),
        }
    }
}

#[when(
    regex = r"^the operator reads the run's journal for position (\d+)(?: with a limit of (\d+))?$"
)]
async fn reads_position(w: &mut Runs, position: u32, limit: String) {
    let limit = (!limit.is_empty()).then(|| limit.parse().unwrap());
    w.read_page(Some(position), limit, None).await;
}

#[when("the operator reads it again with no limit and follows the next cursor")]
async fn reads_again_by_pages(w: &mut Runs) {
    let whole = w.journal.clone().expect("a journal read").unwrap();
    w.read_page(Some(1), None, None).await;
    let first = w.journal.clone().unwrap().unwrap();
    let next = w.next.clone().expect("a next page");
    w.read_page(Some(1), None, Some(next)).await;
    let second = w.journal.clone().unwrap().unwrap();
    w.journals = vec![whole, first, second];
}

#[then("the two pages hold the same 26 entries")]
async fn two_pages_same(w: &mut Runs) {
    let [whole, first, second] = &w.journals[..] else {
        panic!("three reads");
    };
    assert_eq!((first.entries.len(), second.next.clone()), (20, None));
    let paged = [first.entries.clone(), second.entries.clone()].concat();
    assert_eq!(paged, whole.entries);
}

#[given(regex = r#"^an execution completed steps 1 "reserve", 2 "pay" and 3 "ship"$"#)]
async fn completed_three(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    for (position, name) in [(1, "reserve"), (2, "pay"), (3, "ship")] {
        w.completes(position, name, b"1").await;
    }
}

#[then(regex = r#"^it holds the step_began and step_completed entries of "pay" and no other$"#)]
async fn pay_only(w: &mut Runs) {
    let kinds: Vec<_> = w.entries().iter().map(|e| e.kind.clone()).collect();
    assert_eq!(
        kinds,
        [
            JournalKind::StepBegan {
                execution: 1,
                position: 2,
                name: "pay".into(),
                once: false,
                input: None,
                sleep_until: None,
                deadline: None,
            },
            JournalKind::StepCompleted {
                execution: 1,
                position: 2,
                output: b"1".to_vec(),
            },
        ]
    );
    assert_eq!(w.next, None);
}

#[then("the page is empty")]
async fn page_empty(w: &mut Runs) {
    assert_eq!((w.entries().len(), w.next.clone()), (0, None));
}

#[then(regex = r"^the read is refused as invalid, with the reason position_out_of_range$")]
async fn position_refused(w: &mut Runs) {
    let read = w.journal.as_ref().expect("a journal read");
    let refused = read.as_ref().map_err(|e| (e.kind, e.reason.clone()));
    let expected = (ErrorKind::Invalid, Some("position_out_of_range".to_owned()));
    assert_eq!(refused, Err(expected), "{read:?}");
}

#[given(
    regex = r"^(?:another|an) execution completed (\d+) steps(?: with small outputs|, each with an output of ([\d,]+) bytes)$"
)]
async fn completed_steps(w: &mut Runs, steps: u32, bytes: String) {
    let bytes: usize = match bytes.as_str() {
        "" => 1,
        b => b.replace(',', "").parse().unwrap(),
    };
    // A JSON string of that many bytes, quotes included.
    let output = match bytes {
        1 => b"1".to_vec(),
        n => format!("\"{}\"", "a".repeat(n - 2)).into_bytes(),
    };
    w.start().await;
    w.claim_it().await;
    for position in 1..=steps {
        w.completes(position, &format!("s{position}"), &output)
            .await;
    }
}

#[when(regex = r"^the operator reads the run's journal with no limit$")]
async fn reads_no_limit(w: &mut Runs) {
    w.read_page(None, None, None).await;
}

#[then(regex = r"^the page holds entries 1 to 20 and has a next page$")]
async fn first_twenty(w: &mut Runs) {
    assert_eq!(w.numbers(), (1..=20).collect::<Vec<_>>());
    assert!(w.next.is_some());
}

#[when(regex = r"^the operator follows the next cursor with a limit of (\d+)$")]
async fn follows_next(w: &mut Runs, limit: u32) {
    let next = w.next.clone().expect("a next page");
    w.read_page(None, Some(limit), Some(next)).await;
}

#[then(regex = r"^the page holds the rest and has no next page$")]
async fn the_rest(w: &mut Runs) {
    // `created` and `claimed`, then a begin and a completion per step.
    let last = 2 + 2 * w.run().await.steps;
    assert_eq!(w.numbers(), (21..=last).collect::<Vec<_>>());
    assert_eq!(w.next, None);
}

#[when(regex = r"^the operator reads that run's journal with a limit of (\d+)$")]
async fn reads_that_with_limit(w: &mut Runs, limit: u32) {
    w.read_page(None, Some(limit), None).await;
}

#[then(regex = r"^the page stops before its payloads pass 3 MiB, and has a next page$")]
async fn stops_at_3_mib(w: &mut Runs) {
    // Six outputs of 500,000 bytes fit and a seventh would pass 3 MiB: the page ends with the
    // seventh step's begin, which carries no input.
    assert_eq!(w.numbers(), (1..=15).collect::<Vec<_>>());
    let outputs: usize = w
        .entries()
        .iter()
        .map(|e| match &e.kind {
            JournalKind::StepCompleted { output, .. } => output.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(outputs, 3_000_000);
    assert!(outputs + 500_000 > 3 * 1024 * 1024);
    assert!(matches!(
        w.entries().last().unwrap().kind,
        JournalKind::StepBegan { position: 7, .. }
    ));
    assert!(w.next.is_some());
}

#[given(regex = r#"^two runs of "charge", each with more than 20 entries$"#)]
async fn two_long_runs(w: &mut Runs) {
    for _ in 0..2 {
        w.start().await;
        w.claim_it().await;
        for position in 1..=10 {
            w.completes(position, &format!("s{position}"), b"1").await;
        }
    }
}

#[when(regex = r"^the operator reads the second run's journal with the first run's next cursor$")]
async fn reads_with_first_runs_cursor(w: &mut Runs) {
    let first = w.started[w.started.len() - 2].clone();
    let page = w.page_of(first, None, None, None).await.unwrap();
    let next = page.next.expect("more than 20 entries");
    w.read_page(None, None, Some(next)).await;
}

#[then(regex = r"^reading the journal for position 1 does not hold it$")]
async fn position_holds_no_body_failure(w: &mut Runs) {
    w.read_page(Some(1), None, None).await;
    let kinds: Vec<_> = w.entries().iter().map(|e| kind_name(&e.kind)).collect();
    assert_eq!(kinds, ["step_began", "step_completed"]);
}

/// Every `read.db` under `dir`, with its WAL files.
fn read_stores(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if path.is_dir() {
            found.extend(read_stores(&path));
        } else if name.starts_with("read.db") {
            found.push(path);
        }
    }
    found
}

#[given(
    regex = r#"^(\d+) executions each failed step 1 "pay" with code "declined" and a message that names its number, the last for good$"#
)]
async fn failed_each(w: &mut Runs, n: u32) {
    w.start().await;
    w.claim_it().await;
    for k in 1..=n {
        if k > 1 {
            w.retry_claimed().await;
        }
        w.begin_with(1, "pay", None).await;
        let message = format!("declined, attempt {k}");
        w.fail_saying(1, "declined", &message, k == n).await;
    }
}

#[then(
    regex = r"^it holds (\d+) step_began and (\d+) step_failed entries, the failures with attempts 1 to (\d+) and each its own message$"
)]
async fn every_failure(w: &mut Runs, began: usize, failed: usize, last: u32) {
    let entries = w.entries();
    let begun = entries
        .iter()
        .filter(|e| matches!(e.kind, JournalKind::StepBegan { .. }));
    assert_eq!(begun.count(), began, "{entries:?}");
    let failures: Vec<_> = entries
        .iter()
        .filter_map(|e| match &e.kind {
            JournalKind::StepFailed { attempt, error, .. } => {
                Some((*attempt, error.message.clone()))
            }
            _ => None,
        })
        .collect();
    let expected: Vec<_> = (1..=last)
        .map(|k| (k, format!("declined, attempt {k}")))
        .collect();
    assert_eq!(failures.len(), failed);
    assert_eq!(failures, expected);
}

#[then(regex = r"^the last one is final$")]
async fn last_final(w: &mut Runs) {
    let last = w.entries().iter().rev().find_map(|e| match e.kind {
        JournalKind::StepFailed { due_at, .. } => Some(due_at.is_none()),
        _ => None,
    });
    assert_eq!(last, Some(true));
}

#[given(
    regex = r#"^an execution completed step 1 "reserve", then failed the run with code "bug", to be retried$"#
)]
async fn body_failed(w: &mut Runs) {
    w.start().await;
    w.claim_it().await;
    w.begin_with(1, "reserve", None).await;
    w.complete_with(1, b"1").await;
    let req = FailRunRequest {
        lease: w.lease(),
        code: Some("bug".into()),
        message: Some("a bug".into()),
        ..FailRunRequest::default()
    };
    let answer = w.ops().fail_run(&w.executor(), req).await.unwrap();
    assert!(
        matches!(answer, FailRunResponse::Retry { .. }),
        "{answer:?}"
    );
}

#[then(
    regex = r#"^its last entry is body_failed, with execution 1, code "bug", attempt 1 and the time the run is due$"#
)]
async fn last_is_body_failed(w: &mut Runs) {
    let due_at = w.run().await.due_at.expect("a retried run is due");
    let last = &w.entries().last().unwrap().kind;
    let error = RunError {
        code: Some("bug".into()),
        message: "a bug".into(),
        step: None,
    };
    let want = JournalKind::BodyFailed {
        execution: 1,
        error,
        attempt: 1,
        due_at,
    };
    assert_eq!(last, &want);
}

// ---- Waiting for a run to change (#384) ----

impl Runs {
    /// The operator reads the scenario's run, from `seen` and waiting up to `wait` seconds: the
    /// answer, and how long it took.
    async fn read_run_from(&mut self, seen: Option<u32>, wait: Option<u32>) {
        let operator = self.builder().await;
        let req = GetRunRequest {
            run_id: self.run_id.clone().expect("a run"),
            seen_journal_length: seen,
            wait_seconds: wait,
        };
        let sent = std::time::Instant::now();
        self.read_run = Some(self.ops().get_run(&operator, req).await);
        self.took = Some(sent.elapsed());
    }

    /// The run the last read answered, which must be the run as it reads now.
    async fn answered_run(&self) -> Run {
        let read = self.read_run.clone().expect("a read of the run");
        let run = read.unwrap();
        assert_eq!(run, self.run().await, "the run as it is");
        run
    }
}

#[then(regex = r"^the run reads with a journal length of (\d+)$")]
async fn reads_with_length(w: &mut Runs, length: u32) {
    assert_eq!(w.run().await.journal_length, length);
}

#[when(
    regex = r"^the operator reads the run, having seen a journal length of (\d+), waiting up to (\d+) seconds?$"
)]
async fn reads_waiting(w: &mut Runs, seen: u32, wait: u32) {
    w.read_run_from(Some(seen), Some(wait)).await;
}

#[when(
    regex = r"^the operator reads the run, having seen a journal length of (\d+), with no wait$"
)]
async fn reads_without_wait(w: &mut Runs, seen: u32) {
    w.read_run_from(Some(seen), None).await;
}

#[when(
    regex = r"^the operator reads the run, waiting up to (\d+) seconds, having seen no journal length$"
)]
async fn reads_waiting_unseen(w: &mut Runs, wait: u32) {
    w.read_run_from(None, Some(wait)).await;
}

#[then(regex = r"^the read answers the run with a journal length of (\d+), without waiting$")]
async fn answers_at_once(w: &mut Runs, length: u32) {
    assert_eq!(w.answered_run().await.journal_length, length);
    let took = w.took.expect("a read");
    assert!(took < SOONER_THAN_A_READING, "{took:?}");
}

#[then(
    regex = r"^the read answers the run with a journal length of (\d+), after waiting 1 second$"
)]
async fn answers_after_the_wait(w: &mut Runs, length: u32) {
    assert_eq!(w.answered_run().await.journal_length, length);
    let took = w.took.expect("a read");
    let asked = Duration::from_secs(1);
    assert!(
        asked <= took && took < SOONER_THAN_A_READING,
        "took {took:?}, asked {asked:?}"
    );
}

#[given(
    regex = r"^the operator is waiting on a read of the run, having seen a journal length of (\d+)$"
)]
fn waiting_read(w: &mut Runs, seen: u32) {
    // The read is sent with the next step's call, so that the two run at once.
    w.waiting_read = Some(seen);
}

#[when("the executor completes step 1")]
async fn completes_while_read_waits(w: &mut Runs) {
    let seen = w.waiting_read.take().expect("a waiting read");
    let operator = w.builder().await;
    let (ops, executor) = (w.ops(), w.executor());
    let read = GetRunRequest {
        run_id: w.run_id.clone().expect("a run"),
        seen_journal_length: Some(seen),
        wait_seconds: Some(20),
    };
    let complete = CompleteStepRequest {
        lease: w.lease(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    let (tx, readings) = std::sync::mpsc::channel();
    *w.told.lock().unwrap() = Some(tx);
    let sent = std::time::Instant::now();
    let read = {
        let mut read = std::pin::pin!(ops.get_run(&operator, read));
        // Its admission, then its read and the admission after it: it found the run unchanged
        // and waits.
        let mut readings_seen = 0;
        while readings_seen < 2 {
            tokio::select! {
                biased;
                early = &mut read => panic!("the read answered before the run changed: {early:?}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
            readings_seen += readings.try_iter().count();
        }
        let (read, completed) = tokio::join!(read, ops.complete_step(&executor, complete));
        completed.unwrap();
        read
    };
    *w.told.lock().unwrap() = None;
    w.took = Some(sent.elapsed());
    w.read_run = Some(read);
}

#[then(
    regex = r"^the read answers the run with a journal length of (\d+), without waiting for the end$"
)]
async fn answers_on_the_change(w: &mut Runs, length: u32) {
    answers_at_once(w, length).await;
}

#[then(
    regex = r#"^the read of the run is refused as invalid, with (the reason \S+|no reason), the message "(.*)" and (the hint "[^"]*"|no hint)$"#
)]
fn run_read_refused(w: &mut Runs, reason: String, message: String, hint: String) {
    let reason = reason.strip_prefix("the reason ").map(str::to_owned);
    let hint = hint
        .strip_prefix("the hint \"")
        .map(|h| h.trim_end_matches('"').to_owned());
    let read = w.read_run.as_ref().expect("a read of the run");
    let refused = read
        .as_ref()
        .map_err(|e| (e.kind, e.reason.clone(), e.message.clone(), e.hint.clone()));
    assert_eq!(
        refused,
        Err((ErrorKind::Invalid, reason, message, hint)),
        "{read:?}"
    );
}
