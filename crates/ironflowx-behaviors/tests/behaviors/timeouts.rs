//! `timeouts.feature`, on the scenario's `Runs`, function "charge". "The operator" and "the
//! builder" are the builder's key. Under either adapter the clock is the scenario's `ManualClock`,
//! and "the engine fires its timers" calls `fire_due` on the engine the test holds.

use cucumber::{given, then, when};
use ironflowx_core::{Clock, Emitter, ErrorKind, Timestamp};
use ironflowx_operations::{FireLimit, Fired};
use ironflowx_proto::{
    CompleteRunRequest, GetRunJournalRequest, GetRunRequest, JournalKind, ListEventsRequest,
    Operations, PutFunctionRequest, RunStatus,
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
        let error = run.error.expect("an error");
        assert_eq!(
            (run.status, error.code.as_deref(), error.step),
            (RunStatus::Failed, Some(TIMED_OUT), None)
        );
        // The clock moved to the deadline and stays there through the fire.
        let now = Some(self.clock.now());
        assert_eq!(
            (run.ended_at, run.deadline),
            (now, now),
            "it failed at its deadline"
        );
    }
}

#[given(regex = r#"^function "charge" with code "v1", run_timeout_seconds (\d+)$"#)]
async fn timed(w: &mut Runs, seconds: u32) {
    w.timeouts.run_timeout_seconds = Some(seconds);
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(seconds),
        ..PutFunctionRequest::default()
    };
    w.put_def(req).await.unwrap();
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
