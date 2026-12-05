//! `timeouts.feature`, on the scenario's `Runs`, function "charge". "The operator" and "the
//! builder" are the builder's key. Under either adapter the clock is the scenario's `ManualClock`,
//! and "the engine fires its timers" calls `fire_due` on the engine the test holds.

use cucumber::{given, then, when};
use ironflowx_core::{Clock, Emitter, ErrorKind};
use ironflowx_operations::FireLimit;
use ironflowx_proto::{
    CompleteRunRequest, GetRunJournalRequest, JournalKind, ListEventsRequest, Operations,
    PutFunctionRequest, RunStatus,
};

use super::Runs;

const TIMED_OUT: &str = "ironflowx.run_timed_out";

impl Runs {
    async fn fire_timers(&mut self) {
        let fired = self.ops().engine().fire_due(FireLimit::MAX).await;
        fired.expect("the engine fires");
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
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(seconds),
        step_timeout_seconds: None,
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

#[when(regex = r#"^the builder puts "charge" with code "v1" and (run_timeout_seconds) (\d+)$"#)]
async fn puts_timeout(w: &mut Runs, _field: String, seconds: u32) {
    let req = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(seconds),
        step_timeout_seconds: None,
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
