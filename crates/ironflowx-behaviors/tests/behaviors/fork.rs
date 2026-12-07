//! Fork scenarios share the journal's engine, clock, keys and execution steps.
use super::*;
use ironflowx_proto::{
    EmitRequest, ForkRunRequest, ForkRunResponse, ForkSource, ListEventsRequest, ListRunsRequest,
    StartRunResponse,
};

#[derive(Default)]
pub(super) struct Fork {
    source: Option<Run>,
    reply: Option<Result<ForkRunResponse, OpError>>,
    begun: Option<BeginStepResponse>,
    journal_before_begin: Vec<JournalEntry>,
    once_answers: Vec<BeginStepResponse>,
    event: Option<ironflowx_proto::Event>,
    /// The answer to the first of two keyed forks.
    first: Option<ForkRunResponse>,
    /// A run started with a key, and the answer to a keyed start.
    keyed: Option<String>,
    start: Option<Result<StartRunResponse, OpError>>,
}

async fn fork(w: &mut ForkWorld, source: String, step: u32, code: Option<String>, cx: Call) {
    fork_keyed(w, source, step, code, None, cx).await;
}

async fn fork_keyed(
    w: &mut ForkWorld,
    source: String,
    step: u32,
    code: Option<String>,
    key: Option<String>,
    cx: Call,
) {
    w.tick();
    w.fork.reply = Some(
        w.ops()
            .fork_run(
                &cx,
                ForkRunRequest {
                    run_id: source,
                    from_step: step,
                    code,
                    idempotency_key: key,
                },
            )
            .await,
    );
    if let Ok(reply) = w.fork.reply.as_ref().unwrap() {
        w.run_id = Some(reply.run_id.to_string());
        w.runs.push(reply.run_id.to_string());
    }
}

async fn fork_source(w: &mut ForkWorld, step: u32, code: Option<String>) {
    fork_source_keyed(w, step, code, None).await;
}

async fn fork_source_keyed(
    w: &mut ForkWorld,
    step: u32,
    code: Option<String>,
    key: Option<String>,
) {
    if w.fork.source.is_none() {
        w.fork.source = Some(w.get().await);
    }
    fork_keyed(
        w,
        w.fork.source.as_ref().unwrap().run_id.to_string(),
        step,
        code,
        key,
        w.operator(),
    )
    .await;
}

async fn fail_at(w: &mut ForkWorld, position: u32) {
    let answer = w
        .fail_run(FailRunRequest {
            failed_step: Some(position),
            ..Default::default()
        })
        .await;
    assert!(matches!(answer, FailRunResponse::Ended(_)));
}

#[given(regex = r#"^a run of "charge" was started with input (.+)$"#)]
async fn with_input(w: &mut ForkWorld, input: String) {
    w.tick();
    let req = StartRunRequest {
        function: "charge".into(),
        input: Some(input.into_bytes()),
        ..Default::default()
    };
    let reply = w.ops().start_run(&w.operator(), req).await.unwrap();
    w.run_id = Some(reply.run_id.to_string());
    w.runs.push(reply.run_id.to_string());
}

async fn failed_source(w: &mut ForkWorld, output: &str) {
    w.claim().await;
    w.completes(1, "reserve", output).await;
    w.begin(2, "pay", None).await;
    w.fail_step(2, "declined", true).await;
    fail_at(w, 2).await;
}

#[given(r#"an execution completed step 1 "reserve", failed step 2 "pay" for good, and failed the run naming step 2"#)]
async fn failed(w: &mut ForkWorld) {
    failed_source(w, "1").await;
}

#[given(
    regex = r#"^the source of FRK-001(, (?:whose step 1 "reserve" was completed with output .+|with step 1 recorded and step 2 failed for good|on code "v1"|and the operator forked it from step 2(?: with key "[^"]+")?))?$"#
)]
async fn source(w: &mut ForkWorld, detail: String) {
    with_input(w, r#"{"order": 7}"#.into()).await;
    failed_source(w, detail.split_once("with output ").map_or("1", |(_, o)| o)).await;
    if detail.contains("operator forked") {
        let key = detail.split('"').nth(1).map(str::to_owned);
        fork_source_keyed(w, 2, None, key).await;
        w.fork.reply.as_ref().unwrap().as_ref().unwrap();
    }
}

// ---- Keys ----

#[when(
    regex = r#"^the operator forks it from step 2 with key "([^"]+)", twice, the second time from step 1$"#
)]
async fn fork_twice(w: &mut ForkWorld, key: String) {
    fork_source_keyed(w, 2, None, Some(key.clone())).await;
    w.fork.first = Some(w.fork.reply.take().unwrap().unwrap());
    fork_source_keyed(w, 1, None, Some(key)).await;
}

#[then("both answers name one run, the second as a duplicate")]
fn one_run(w: &mut ForkWorld) {
    let first = w.fork.first.as_ref().unwrap();
    let second = w.fork.reply.as_ref().unwrap().as_ref().unwrap();
    assert!(!first.duplicate);
    assert!(second.duplicate);
    assert_eq!(second.run_id, first.run_id);
    assert_ne!(first.run_id, w.fork.source.as_ref().unwrap().run_id);
}

#[then(regex = r"^that run has (\d+) steps?$")]
async fn that_run_has(w: &mut ForkWorld, steps: u32) {
    let first = w.fork.first.as_ref().unwrap().run_id.to_string();
    let r = w
        .ops()
        .get_run(
            &w.operator(),
            GetRunRequest {
                run_id: first,
                ..GetRunRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(r.steps, steps);
}

async fn start_keyed(w: &mut ForkWorld, function: &str, key: &str) {
    w.tick();
    let req = StartRunRequest {
        function: function.into(),
        idempotency_key: Some(key.into()),
        ..Default::default()
    };
    w.fork.start = Some(w.ops().start_run(&w.operator(), req).await);
}

#[given(
    regex = r#"^function "refund" with code "v1"(?:, and a run of "refund" started with key "([^"]+)")?$"#
)]
async fn refund(w: &mut ForkWorld, key: String) {
    w.put("refund").await;
    if !key.is_empty() {
        start_keyed(w, "refund", &key).await;
        w.fork.start.take().unwrap().unwrap();
    }
}

#[given(regex = r#"^a run of "charge" was started with key "([^"]+)"$"#)]
async fn charge_keyed(w: &mut ForkWorld, key: String) {
    start_keyed(w, "charge", &key).await;
    let reply = w.fork.start.take().unwrap().unwrap();
    assert!(!reply.duplicate);
    w.fork.keyed = Some(reply.run_id.to_string());
}

#[when(regex = r#"^the operator forks the source with key "([^"]+)"$"#)]
async fn fork_with_key(w: &mut ForkWorld, key: String) {
    fork_source_keyed(w, 2, None, Some(key)).await;
}

#[when(regex = r#"^the operator forks it from step (\d+) with key "([^"]+)"$"#)]
async fn fork_at_with_key(w: &mut ForkWorld, n: u32, key: String) {
    fork_source_keyed(w, n, None, Some(key)).await;
}

/// The refusal of a key another function's run holds: one reason, message and hint for a start
/// and a fork (O18).
fn other_function(err: &OpError) {
    assert_eq!(
        (
            err.kind,
            err.reason.as_deref(),
            err.message.as_str(),
            err.hint.as_deref()
        ),
        (
            ErrorKind::Conflict,
            Some("idempotency_key_other_function"),
            "this key made a run of another function",
            Some("use another key"),
        )
    );
}

#[then("the fork is refused as a conflict, with the reason idempotency_key_other_function")]
fn fork_conflict(w: &mut ForkWorld) {
    other_function(w.fork.reply.as_ref().unwrap().as_ref().unwrap_err());
}

#[then("the answer is that started run, as a duplicate")]
fn started_run(w: &mut ForkWorld) {
    let reply = w.fork.reply.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(Some(reply.run_id.to_string()), w.fork.keyed);
    assert!(reply.duplicate);
}

#[when(regex = r#"^the operator starts a run of "refund" with key "([^"]+)"$"#)]
async fn start_refund(w: &mut ForkWorld, key: String) {
    start_keyed(w, "refund", &key).await;
}

#[then(
    r#"the start is refused as a conflict, with the reason idempotency_key_other_function, the message "this key made a run of another function" and the hint "use another key""#
)]
fn start_conflict(w: &mut ForkWorld) {
    other_function(w.fork.start.as_ref().unwrap().as_ref().unwrap_err());
}

#[then(regex = r#"^no run of "refund" exists$"#)]
async fn no_refund(w: &mut ForkWorld) {
    let req = ListRunsRequest {
        function: Some("refund".into()),
        ..Default::default()
    };
    let page = w.ops().list_runs(&w.operator(), req).await.unwrap();
    assert_eq!(page.runs, []);
}

#[then("the source's journal holds one forked entry")]
async fn one_forked(w: &mut ForkWorld) {
    let source = w.fork.source.as_ref().unwrap().run_id.to_string();
    let entries = w.journal_as(&w.operator(), source).await.unwrap();
    let forked = entries
        .iter()
        .filter(|e| matches!(e.kind, JournalKind::ForkTo { .. }))
        .count();
    assert_eq!(forked, 1);
}

#[given(regex = r"^the operator forked (?:it|that run) from step (\d+)$")]
#[when(regex = r"^the operator forks (?:it|the run|the source|that run) from step (\d+)$")]
async fn fork_at(w: &mut ForkWorld, n: u32) {
    fork_source(w, n, None).await;
}

#[when(regex = r#"^the operator forks the source from step (\d+) with code "([^"]+)"$"#)]
async fn fork_label(w: &mut ForkWorld, n: u32, code: String) {
    fork_source(w, n, Some(code)).await;
}

#[then("the answer is a new run ID, not a duplicate")]
fn new_run(w: &mut ForkWorld) {
    let answer = w.fork.reply.as_ref().unwrap().as_ref().unwrap();
    assert_ne!(answer.run_id, w.fork.source.as_ref().unwrap().run_id);
    assert!(!answer.duplicate);
}

#[then(r#"the fork reads as queued, due at once, with input {"order": 7}, code "v1", 1 step, execution 0, created by the operator"#)]
async fn fresh_fork(w: &mut ForkWorld) {
    let r = w.get().await;
    assert_eq!(r.status, RunStatus::Queued);
    assert_eq!(r.due_at, Some(w.clock.now()));
    assert_eq!(r.created_at, w.clock.now());
    assert_eq!(r.created_by, by(w.operator.as_ref().unwrap()));
    assert_eq!(r.input.as_deref(), Some(br#"{"order": 7}"#.as_slice()));
    assert_eq!(r.code, "v1");
    assert_eq!((r.steps, r.execution), (1, 0));
}

#[then("its forked_from is the source and step 2")]
async fn ancestry(w: &mut ForkWorld) {
    assert_eq!(
        w.get().await.forked_from,
        Some(ForkSource {
            run_id: w.fork.source.as_ref().unwrap().run_id,
            step: 2
        })
    );
}

async fn source_run(w: &ForkWorld) -> Run {
    w.ops()
        .get_run(
            &w.operator(),
            GetRunRequest {
                run_id: w.fork.source.as_ref().unwrap().run_id.to_string(),
                ..GetRunRequest::default()
            },
        )
        .await
        .unwrap()
}
#[then(regex = r"^the source is as it was(, completed)?, but for one journal entry more$")]
async fn unchanged(w: &mut ForkWorld, status: String) {
    let r = source_run(w).await;
    // But for its journal length, which the fork's one `forked` entry on it raises (D186).
    let before = w.fork.source.clone().unwrap();
    let grown = Run {
        journal_length: before.journal_length + 1,
        ..before
    };
    assert_eq!(r, grown);
    if !status.is_empty() {
        assert_eq!(r.status, RunStatus::Completed);
    }
}

async fn begin_as(w: &mut ForkWorld, position: u32, name: String, once: bool) -> BeginStepResponse {
    let req = BeginStepRequest {
        lease: w.lease(),
        position,
        name,
        once,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    w.ops().begin_step(&w.executor(), req).await.unwrap()
}

#[when(regex = r#"^an execution of the fork begins step (\d+) "([^"]+)"(, marked once)?$"#)]
async fn begin_fork(w: &mut ForkWorld, n: u32, name: String, once: String) {
    w.claim().await;
    w.fork.journal_before_begin = w.journal().await;
    w.fork.begun = Some(begin_as(w, n, name, !once.is_empty()).await);
}

#[when(regex = r#"^it begins step (\d+) "([^"]+)"$"#)]
async fn next_step(w: &mut ForkWorld, n: u32, name: String) {
    w.fork.begun = Some(w.begin(n, &name, None).await);
}

#[then(regex = r"^the engine answers completed, with (.+) byte for byte, and nothing is appended$")]
async fn bytes(w: &mut ForkWorld, json: String) {
    assert_eq!(
        w.fork.begun,
        Some(BeginStepResponse::Completed {
            output: json.into_bytes()
        })
    );
    assert_eq!(w.journal().await, w.fork.journal_before_begin);
}
#[then(regex = r"^the engine answers run(?:, with attempt 1)?$")]
fn runs(w: &mut ForkWorld) {
    assert_eq!(
        w.fork.begun,
        Some(BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        })
    );
}

#[given(r#"an execution failed step 1 "lookup" for good with code "missing", completed step 2 "fallback" and completed the run"#)]
async fn recovered(w: &mut ForkWorld) {
    w.start("charge").await;
    w.claim().await;
    w.begin(1, "lookup", None).await;
    w.fail_step(1, "missing", true).await;
    w.completes(2, "fallback", "2").await;
    w.end(2, None).await;
}
#[then(r#"the engine answers failed, with code "missing""#)]
fn missing(w: &mut ForkWorld) {
    assert!(
        matches!(&w.fork.begun,Some(BeginStepResponse::Failed { error }) if error.code.as_deref()==Some("missing"))
    );
}
#[then("the engine answers completed")]
fn completed(w: &mut ForkWorld) {
    assert_eq!(
        w.fork.begun,
        Some(BeginStepResponse::Completed {
            output: b"2".to_vec()
        })
    );
}
#[then("the fork has 0 steps")]
async fn empty(w: &mut ForkWorld) {
    assert_eq!(w.get().await.steps, 0);
}
#[then(r#"an execution of the fork that begins step 1 "reserve" is answered run"#)]
async fn redoes(w: &mut ForkWorld) {
    begin_fork(w, 1, "reserve".into(), String::new()).await;
    runs(w);
}

#[then(
    regex = r"^the fork is refused as invalid, with the reason ([a-z_]+)(, and a hint that names step 3)?$"
)]
fn invalid(w: &mut ForkWorld, reason: String, hint: String) {
    let err = w.fork.reply.as_ref().unwrap().as_ref().unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    assert_eq!(err.reason.as_deref(), Some(reason.as_str()));
    if !hint.is_empty() {
        assert_eq!(err.hint.as_deref(), Some("fork from step 3 or earlier"));
    }
}
#[then("no run was created")]
async fn no_fork(w: &mut ForkWorld) {
    let page = w
        .ops()
        .list_runs(&w.operator(), Default::default())
        .await
        .unwrap();
    assert_eq!(page.runs.len(), 1);
    assert_eq!(page.runs[0].run_id, w.fork.source.as_ref().unwrap().run_id);
}
#[given(r#"the builder put "charge" with code "v2""#)]
async fn v2(w: &mut ForkWorld) {
    w.ops()
        .put_function(
            &w.operator(),
            PutFunctionRequest {
                name: "charge".into(),
                code: "v2".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}
#[then(regex = r#"^(?:the|that) fork has code "([^"]+)"$"#)]
async fn labelled(w: &mut ForkWorld, code: String) {
    assert_eq!(w.get().await.code, code);
}
#[then(r#"the source still has code "v1""#)]
async fn original_label(w: &mut ForkWorld) {
    assert_eq!(source_run(w).await.code, "v1");
}

#[given(r#""charge" was put with trigger "order.placed", and an event "order.placed" created a run that failed"#)]
async fn triggered(w: &mut ForkWorld) {
    w.ops()
        .put_function(
            &w.operator(),
            PutFunctionRequest {
                name: "charge".into(),
                code: "v1".into(),
                triggers: vec!["order.placed".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let sent = w
        .ops()
        .emit(
            &w.operator(),
            EmitRequest {
                name: "order.placed".into(),
                data: Some(br#"{"n":7}"#.to_vec()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let event = w
        .ops()
        .get_event(
            &w.operator(),
            ironflowx_proto::GetEventRequest::EventId(sent.event_id.to_string()),
        )
        .await
        .unwrap();
    let page = w
        .ops()
        .list_runs(
            &w.operator(),
            ListRunsRequest {
                event_id: Some(event.event_id.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    w.run_id = Some(page.runs[0].run_id.to_string());
    w.fork.event = Some(event);
    w.claim().await;
    fail_body(w).await;
}
async fn fail_body(w: &mut ForkWorld) {
    w.fail_run(FailRunRequest {
        message: Some("body failed".into()),
        final_failure: Some(true),
        ..Default::default()
    })
    .await;
}
#[then("a claim of the fork returns the whole event")]
async fn event(w: &mut ForkWorld) {
    w.claim().await;
    assert_eq!(w.claim.as_ref().unwrap().event, w.fork.event);
}
#[then("listing runs by that event's ID gives the fork and its source")]
async fn listed(w: &mut ForkWorld) {
    let page = w
        .ops()
        .list_runs(
            &w.operator(),
            ListRunsRequest {
                event_id: Some(w.fork.event.as_ref().unwrap().event_id.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        page.runs
            .iter()
            .map(|r| r.run_id.to_string())
            .collect::<Vec<_>>(),
        [
            w.run_id(),
            w.fork.source.as_ref().unwrap().run_id.to_string()
        ]
    );
}
#[then("no event was emitted by the fork")]
async fn no_event(w: &mut ForkWorld) {
    let e = w
        .ops()
        .list_events(&w.operator(), Default::default())
        .await
        .unwrap();
    assert_eq!(e.events.len(), 2);
    assert_eq!(e.events[0].name, "ironflowx.run.failed");
}

#[given(r#""charge" was put with max_attempts 3"#)]
async fn budget(w: &mut ForkWorld) {
    w.ops()
        .put_function(
            &w.operator(),
            PutFunctionRequest {
                name: "charge".into(),
                code: "v1".into(),
                max_attempts: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}
#[given(r#"step 2 "pay" of a run failed 3 times, and the run failed naming it, at execution 3"#)]
async fn exhausted(w: &mut ForkWorld) {
    w.start("charge").await;
    w.claim().await;
    w.completes(1, "reserve", "1").await;
    for attempt in 1..=3 {
        assert_eq!(
            w.begin(2, "pay", None).await,
            BeginStepResponse::Run {
                attempt,
                timeout_at: None
            }
        );
        let req = FailStepRequest {
            lease: w.lease(),
            position: 2,
            message: "failed".into(),
            ..Default::default()
        };
        let reply = w.ops().fail_step(&w.executor(), req).await.unwrap();
        if let FailStepResponse::Retry { due_at } = reply {
            w.due = Some(due_at);
            w.come_due();
            w.claim().await;
        }
    }
    fail_at(w, 2).await;
    assert_eq!(w.get().await.execution, 3);
}
#[then("the fork reads with execution 1, no body failure and no lost lease")]
async fn counts(w: &mut ForkWorld) {
    let r = w.get().await;
    assert_eq!((r.execution, r.body_failures, r.lost_leases), (1, 0, 0));
}

#[given(r#"an execution completed steps 1 "reserve" and 2 "pay" and completed the run"#)]
async fn ended(w: &mut ForkWorld) {
    w.start("charge").await;
    w.claim().await;
    w.completes(1, "reserve", "1").await;
    w.completes(2, "pay", "2").await;
    w.end(2, None).await;
}
#[then("the fork is queued with 1 step")]
async fn queued(w: &mut ForkWorld) {
    let r = w.get().await;
    assert_eq!((r.status, r.steps), (RunStatus::Queued, 1));
}
#[given(r#"an execution completed step 1 "reserve" and began step 2 "pay""#)]
async fn held(w: &mut ForkWorld) {
    w.start("charge").await;
    w.claim().await;
    w.completes(1, "reserve", "1").await;
    w.begin(2, "pay", None).await;
}
#[when("the first execution completes step 2 and the run")]
async fn finish_source(w: &mut ForkWorld) {
    w.complete_step(2, "2").await;
    w.end(2, None).await;
}
#[then("the source reads as completed with 2 steps")]
async fn finished(w: &mut ForkWorld) {
    let r = source_run(w).await;
    assert_eq!((r.status, r.steps), (RunStatus::Completed, 2));
}

#[given(regex = r#"^run A completed step 1 "reserve" with output (.+) and failed$"#)]
async fn a(w: &mut ForkWorld, output: String) {
    w.start("charge").await;
    w.claim().await;
    w.completes(1, "reserve", &output).await;
    fail_body(w).await;
}
#[given(
    regex = r#"^run B is a fork of A from step 2, which completed step 2 "pay" with output (.+) and failed$"#
)]
async fn b(w: &mut ForkWorld, output: String) {
    fork_source(w, 2, None).await;
    w.claim().await;
    w.completes(2, "pay", &output).await;
    fail_body(w).await;
}
#[when("the operator forks B from step 3, as run C")]
async fn c(w: &mut ForkWorld) {
    fork(w, w.run_id(), 3, None, w.operator()).await;
}
#[then("C's journal has carried entries for steps 1 and 2, with origins A and B")]
async fn origins(w: &mut ForkWorld) {
    let entries = w.journal().await;
    assert_eq!(entries.len(), 3);
    for (i, e) in entries[1..].iter().enumerate() {
        assert!(
            matches!(&e.kind,JournalKind::Carried{position,origin,..} if *position==i as u32 + 1 && origin.to_string()==w.runs[i])
        );
    }
}
#[then(
    regex = r#"^an execution of C that begins step 1 "reserve" is answered completed, with (.+)$"#
)]
async fn c_replay(w: &mut ForkWorld, output: String) {
    begin_fork(w, 1, "reserve".into(), String::new()).await;
    bytes(w, output).await;
}

#[given(r#"an execution began step 1 "pay", marked once, and its lease's deadline passed"#)]
async fn open_once(w: &mut ForkWorld) {
    w.start("charge").await;
    w.claim().await;
    assert_eq!(
        begin_as(w, 1, "pay".into(), true).await,
        BeginStepResponse::Run {
            attempt: 1,
            timeout_at: None
        }
    );
    w.clock.step(10_001);
}
#[given(r#"another execution was told "ironflowx.unknown_outcome" for step 1 and failed the run naming it"#)]
async fn unknown(w: &mut ForkWorld) {
    w.claim().await;
    assert!(
        matches!(begin_as(w,1,"pay".into(),true).await,BeginStepResponse::Failed{error} if error.code.as_deref()==Some("ironflowx.unknown_outcome"))
    );
    fail_at(w, 1).await;
}
#[given(
    regex = r#"^an execution completed step 1 "pay", marked once, with output (.+), and the run failed at step 2$"#
)]
async fn paid(w: &mut ForkWorld, output: String) {
    w.start("charge").await;
    w.claim().await;
    begin_as(w, 1, "pay".into(), true).await;
    w.complete_step(1, &output).await;
    w.begin(2, "next", None).await;
    w.fail_step(2, "declined", true).await;
    fail_at(w, 2).await;
}
#[when(r#"three executions of the fork, each claiming after the one before released the run, begin step 1 "pay", marked once"#)]
async fn three(w: &mut ForkWorld) {
    for _ in 0..3 {
        w.claim().await;
        let reply = begin_as(w, 1, "pay".into(), true).await;
        w.fork.once_answers.push(reply);
        w.ops()
            .release_run(&w.executor(), ReleaseRunRequest { lease: w.lease() })
            .await
            .unwrap();
    }
}
#[then(regex = r"^each is answered completed, with (.+)$")]
fn all_paid(w: &mut ForkWorld, output: String) {
    assert_eq!(
        w.fork.once_answers,
        vec![
            BeginStepResponse::Completed {
                output: output.into_bytes()
            };
            3
        ]
    );
}

#[when("the operator reads the fork's journal")]
async fn fork_journal(w: &mut ForkWorld) {
    w.read = Some(Ok(w.journal().await));
}
#[then(r#"it holds a forked entry, from the source and step 2, with the function and the source's input, then a carried entry for step 1 "reserve" with its output and its origin"#)]
fn notes(w: &mut ForkWorld) {
    let s = w.fork.source.as_ref().unwrap();
    let e = w.entries();
    assert_eq!(e.len(), 2);
    assert_eq!(
        e[0].kind,
        JournalKind::ForkFrom {
            function: "charge".into(),
            code: "v1".into(),
            input: s.input.clone(),
            event_id: None,
            source: ForkSource {
                run_id: s.run_id,
                step: 2
            },
            deadline: None,
        }
    );
    assert_eq!(
        e[1].kind,
        JournalKind::Carried {
            position: 1,
            name: "reserve".into(),
            once: false,
            input: None,
            output: Some(b"1".to_vec()),
            error: None,
            origin: s.run_id
        }
    );
}
#[then("both entries have the fork's time and the operator as their maker")]
fn stamps(w: &mut ForkWorld) {
    for e in w.entries() {
        assert_eq!(e.at, w.clock.now());
        assert_eq!(e.by, by(w.operator.as_ref().unwrap()));
    }
}
#[then("replaying the entries gives the fork as the operator gets it")]
async fn replayed(w: &mut ForkWorld) {
    let got = w.get().await;
    assert_eq!(
        super::super::runs::journal::replayed(w.run_id().parse().unwrap(), w.entries()),
        got
    );
}
#[when("the operator reads the source's journal")]
async fn source_journal(w: &mut ForkWorld) {
    w.read = Some(
        w.journal_as(
            &w.operator(),
            w.fork.source.as_ref().unwrap().run_id.to_string(),
        )
        .await,
    );
}
#[then("its last entry is forked, to the new run, at step 2, by the operator")]
fn to(w: &mut ForkWorld) {
    assert_eq!(
        w.last(),
        &JournalKind::ForkTo {
            run: w.run_id().parse().unwrap(),
            step: 2
        }
    );
    assert_eq!(
        w.entries().last().unwrap().by,
        by(w.operator.as_ref().unwrap())
    );
}
#[then(r#"the fork reads as failed, with code "ironflowx.step_order", naming position 1, "reserve" and "hold""#)]
async fn mismatch(w: &mut ForkWorld) {
    let r = w.get().await;
    assert_eq!(r.status, RunStatus::Failed);
    let e = r.error.unwrap();
    assert_eq!(e.code.as_deref(), Some("ironflowx.step_order"));
    assert_eq!(
        e.step,
        Some(StepRef {
            position: 1,
            name: "reserve".into()
        })
    );
    assert!(e.message.contains("hold"));
}
#[when(r#"a key with scope "read" alone forks it from step 2"#)]
async fn reader(w: &mut ForkWorld) {
    let cx = call(&w.create(&[Scope::Read]).await);
    fork(w, w.run_id(), 2, None, cx).await;
}
#[when("the executor forks it from step 2")]
async fn execution_key(w: &mut ForkWorld) {
    fork(w, w.run_id(), 2, None, w.executor()).await;
}
#[when("the operator forks a run that does not exist")]
async fn absent(w: &mut ForkWorld) {
    fork(
        w,
        "0190b5f0-0000-7000-8000-000000000099".into(),
        1,
        None,
        w.operator(),
    )
    .await;
}
#[then(regex = r"^the fork is refused as (permission denied|not found)$")]
fn refused_fork(w: &mut ForkWorld, kind: String) {
    let expected = if kind == "not found" {
        ErrorKind::NotFound
    } else {
        ErrorKind::PermissionDenied
    };
    assert_eq!(
        w.fork.reply.as_ref().unwrap().as_ref().unwrap_err().kind,
        expected
    );
}

#[when(r#"an execution of the fork begins step 1 "reserve", is answered completed, and completes the run with 1 step"#)]
async fn fork_end(w: &mut ForkWorld) {
    w.claim().await;
    assert!(matches!(
        w.begin(1, "reserve", None).await,
        BeginStepResponse::Completed { .. }
    ));
    w.end(1, None).await;
}
#[then(r#"the events hold one "ironflowx.run.failed" for the source and one "ironflowx.run.completed" for the fork"#)]
async fn events(w: &mut ForkWorld) {
    let page = w
        .ops()
        .list_events(&w.operator(), ListEventsRequest::default())
        .await
        .unwrap();
    assert_eq!(page.events.len(), 2);
    for (e, name, id) in [
        (&page.events[0], "ironflowx.run.completed", w.run_id()),
        (
            &page.events[1],
            "ironflowx.run.failed",
            w.fork.source.as_ref().unwrap().run_id.to_string(),
        ),
    ] {
        assert_eq!(e.name, name);
        let data: serde_json::Value = serde_json::from_slice(&e.data).unwrap();
        assert_eq!(data["run_id"], id);
    }
}
