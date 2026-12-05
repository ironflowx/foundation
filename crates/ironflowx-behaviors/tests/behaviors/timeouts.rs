//! `timeouts.feature`, on the scenario's `Runs`, function "charge". "The operator" and "the
//! builder" are the builder's key. Under either adapter the clock is the scenario's `ManualClock`,
//! and "the engine fires its timers" calls `fire_due` on the engine the test holds.

use cucumber::{given, then, when};
use ironflowx_core::{Clock, Emitter, ErrorKind, Timestamp};
use ironflowx_operations::{FireLimit, Fired};
use ironflowx_proto::{
    CompleteRunRequest, ForkRunRequest, GetRunJournalRequest, GetRunRequest, JournalKind,
    ListEventsRequest, Operations, PutFunctionRequest, RelabelRunRequest, RunStatus,
};

use super::Runs;

const TIMED_OUT: &str = "ironflowx.run_timed_out";

/// What this file's steps keep between them.
#[derive(Default)]
pub struct State {
    /// The run timeout the scenario put, and when each run it started was started, in order.
    run_timeout_seconds: Option<u32>,
    started_at: Vec<Timestamp>,
    /// What the last fire answered.
    fired: Option<Fired>,
    /// A run's deadline as a step read it, for a later step to compare.
    kept: Option<Timestamp>,
    /// The fork the operator made, and when.
    fork: Option<(String, Timestamp)>,
}

impl Runs {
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
        // Its deadline is its creation's time plus the timeout the scenario put first, and the
        // fire ended it at the clock's time, which no step moves after the fire.
        let now = self.clock.now();
        let deadline = self.first_deadline(&run);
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

#[given(regex = r#"^function "(charge|remind)" with code "v1", run_timeout_seconds (\d+)$"#)]
async fn timed(w: &mut Runs, name: String, seconds: u32) {
    w.timeouts.run_timeout_seconds = Some(seconds);
    w.put_timed(&name, seconds).await;
}

#[given(
    regex = r#"^function "charge" with code "v1", run_timeout_seconds (\d+), and a run of it was started$"#
)]
async fn timed_and_started(w: &mut Runs, seconds: u32) {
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
        ironflowx_proto::BeginStepResponse::Run { attempt: 1 }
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

#[when(regex = r"^the clock moves (\d+) seconds and the engine fires its timers$")]
async fn moves_and_fires(w: &mut Runs, seconds: i64) {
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

#[when(regex = r#"^the builder puts "charge" with code "v1" and (run_timeout_seconds) (\d+)$"#)]
async fn puts_timeout(w: &mut Runs, _field: String, seconds: u32) {
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(seconds),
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
