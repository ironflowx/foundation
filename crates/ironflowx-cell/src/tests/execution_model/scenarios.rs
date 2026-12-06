use super::*;

fn lease_commands(lease: &str) -> [Command; 6] {
    [
        begin(lease, 1, false, b"null"),
        complete_step(lease, 1, b"null"),
        fail_step(lease, 1, false),
        complete(lease, 0, b"null"),
        fail_body(lease, false),
        release(lease),
    ]
}

fn lease_refusal(kind: ErrorKind, hint: Option<&str>) -> Refusal {
    match (kind, hint) {
        (ErrorKind::NotFound, None) => Refusal::not_found("run not found"),
        (ErrorKind::Conflict, STALE) => {
            Refusal::conflict("the lease is not the run's current execution")
                .with_hint(STALE.unwrap())
        }
        (ErrorKind::Conflict, FOREIGN) => {
            Refusal::conflict("the lease is held by another key").with_hint(FOREIGN.unwrap())
        }
        (ErrorKind::Conflict, OVER) => {
            Refusal::conflict("the execution is over").with_hint(OVER.unwrap())
        }
        (ErrorKind::Conflict, TIMED_OUT_HINT) => {
            Refusal::conflict("this execution timed out").with_hint(TIMED_OUT_HINT.unwrap())
        }
        _ => panic!("unexpected lease refusal {kind:?}, {hint:?}"),
    }
}

async fn check_fence(m: &Model, who: usize, lease: &str, kind: ErrorKind, hint: Option<&str>) {
    for command in lease_commands(lease) {
        m.refused(who, command, kind, hint).await;
    }
    m.answered(
        who,
        heartbeat(&[lease]),
        Answer::Renewed(vec![Err(lease_refusal(kind, hint))]),
    )
    .await;
}

fn invalid_lease_commands(lease: &str) -> Vec<Command> {
    let mut both_forms = fail_from_step(lease, 1);
    if let Command::FailRun { final_failure, .. } = &mut both_forms {
        *final_failure = Some(false);
    }
    vec![
        begin(lease, 0, false, b"null"),
        complete_step(lease, 0, b"null"),
        fail_step(lease, 0, false),
        complete(lease, 0, b"{"),
        both_forms,
    ]
}

/// A common open step and a recorded step are chosen by the script, so this table evaluates
/// the replies against known history, including when the request asks for an unrecorded step.
enum Over<'a> {
    Released(Timestamp),
    Retried(RetryTarget, Timestamp),
    /// A relabel ended it: answered as a release is, but for `ReleaseRun` (OPR-8).
    Relabelled,
    Ended(&'a RunEnd),
}

async fn check_over(m: &Model, who: usize, lease: &Lease, state: Over<'_>) {
    let text = lease.to_string();
    let recorded = m
        .steps
        .get(&(lease.run, 1))
        .and_then(|step| step.output.as_ref())
        .unwrap();
    let replay = Answer::StepCompleted {
        output: recorded.clone(),
    };
    m.answered(who, complete_step(&text, 1, b"false"), replay.clone())
        .await;
    m.answered(who, fail_step(&text, 1, true), replay).await;
    let failure = m
        .steps
        .get(&(lease.run, 2))
        .and_then(|step| step.error.clone());
    if let Some(error) = &failure {
        m.answered(
            who,
            complete_step(&text, 2, b"true"),
            Answer::StepFailed {
                error: error.clone(),
            },
        )
        .await;
    } else {
        m.over(who, complete_step(&text, 2, b"true")).await;
    }
    m.answered(
        who,
        heartbeat(&[&text]),
        Answer::Renewed(vec![Err(lease_refusal(ErrorKind::Conflict, OVER))]),
    )
    .await;
    match state {
        Over::Released(due_at) => {
            m.answered(who, release(&text), Answer::Released { due_at })
                .await;
        }
        Over::Retried(..) | Over::Relabelled | Over::Ended(_) => {
            m.over(who, release(&text)).await;
        }
    }
    if let Over::Ended(end) = state {
        m.answered(
            who,
            begin(&text, 2, false, b"null"),
            Answer::StepBegun(Begun::Ended(end.clone())),
        )
        .await;
        m.answered(
            who,
            complete(&text, 99, b"true"),
            Answer::RunEnded(end.clone()),
        )
        .await;
        m.answered(
            who,
            fail_from_step(&text, 99),
            Answer::RunEnded(end.clone()),
        )
        .await;
    } else {
        m.over(who, begin(&text, 1, false, b"null")).await;
        m.over(who, complete(&text, 99, b"true")).await;
        if let Over::Retried(RetryTarget::Body, due_at) = state {
            m.answered(who, fail_body(&text, true), Answer::Retried { due_at })
                .await;
        } else {
            m.over(who, fail_body(&text, true)).await;
        }
    }
    if let Some(error) = failure {
        m.answered(who, fail_step(&text, 2, true), Answer::StepFailed { error })
            .await;
    } else if let Over::Retried(RetryTarget::Step(2), due_at) = state {
        m.answered(who, fail_step(&text, 2, true), Answer::Retried { due_at })
            .await;
    } else {
        m.over(who, fail_step(&text, 2, true)).await;
    }
    m.over(who, complete_step(&text, 3, b"null")).await;
    m.over(who, fail_step(&text, 3, true)).await;
    m.check_run(lease.run).await;
}

fn order_event(key: Option<&str>, data: Vec<u8>) -> Emit {
    Emit {
        data: Some(data),
        metadata: Some(br#"{"trace": "model"}"#.to_vec()),
        version: Some(3),
        idempotency_key: key.map(str::to_owned),
        ..named("order.placed")
    }
}

async fn creation(m: &mut Model, rng: &mut Seed) {
    m.put(def("notify", "v1", &["order.placed"])).await;
    m.put(def("charge", "v1", &["order.placed"])).await;
    m.put(def("audit", "v1", &["order.paid"])).await;
    m.put(def("charge", "v1", &["order.placed"])).await;
    let input = rng.bytes();
    m.emit(order_event(Some("shared-key"), input.clone())).await;
    m.emit(order_event(Some("shared-key"), rng.bytes())).await;
    m.put(def("charge", "v2", &[])).await;
    // The waiting `charge@v1` run is offered the relabel to v2, sent at once (OPR-5).
    m.send_nexts().await;
    let id = m.start("charge", &input, Some("shared-key")).await;
    m.start("charge", &rng.bytes(), Some("shared-key")).await;
    m.refused(
        0,
        start_with("notify", Some(&input), Some("shared-key")),
        ErrorKind::Conflict,
        Some("use another key"),
    )
    .await;
    m.refused(
        0,
        start_with("absent", Some(&input), Some("shared-key")),
        ErrorKind::NotFound,
        None,
    )
    .await;
    m.invalid(0, start_with("absent", Some(b"{"), Some("shared-key")))
        .await;
    m.invalid(0, start_with("charge", Some(&input), Some("")))
        .await;
    assert!(m.claim(1, &["notify@v2", "audit@v1"]).await.is_none());
    for _ in 0..2 {
        let lease = m.claim(1, &["notify@v1", "charge@v2"]).await.unwrap();
        m.finished(1, &lease, &rng.bytes()).await;
    }
    assert_eq!(m.claim(2, &["charge@v2"]).await.unwrap().run, id);

    m.emit(order_event(None, rng.bytes())).await;
    m.emit(order_event(None, rng.bytes())).await;
    let new = order_event(Some("batch-first"), rng.bytes());
    m.batch(vec![
        order_event(Some("shared-key"), rng.bytes()),
        named(""),
        new.clone(),
        new,
        order_event(Some("batch-last"), rng.bytes()),
    ])
    .await;
}

async fn step_order(m: &mut Model, rng: &mut Seed) {
    m.put(def("order", "v1", &[])).await;
    enum Case {
        Open,
        Resolved,
        Earlier,
        TooFew,
    }
    for case in [Case::Open, Case::Resolved, Case::Earlier, Case::TooFew] {
        m.start("order", &rng.bytes(), None).await;
        let lease = m.claim(0, &["order@v1"]).await.unwrap();
        let text = lease.to_string();
        for position in [0, 2] {
            m.invalid(0, begin(&text, position, false, b"null")).await;
        }
        m.invalid(0, complete_step(&text, 1, b"null")).await;
        m.invalid(0, fail_step(&text, 1, false)).await;
        m.invalid(0, fail_from_step(&text, 1)).await;
        m.open_step(0, &lease, 1, false, &rng.bytes()).await;
        m.clock.set(plus(m.now(), 1));
        m.answered(
            0,
            begin(&text, 1, true, &rng.bytes()),
            Answer::StepBegun(Begun::Run {
                attempt: 1,
                timeout_at: None,
            }),
        )
        .await;
        m.invalid(0, begin(&text, 2, false, b"null")).await;
        m.invalid(0, complete(&text, 2, b"null")).await;
        m.invalid(0, complete(&text, 1, b"null")).await;
        m.check_run(lease.run).await;
        let reference = Some(step_ref(1));
        if !matches!(case, Case::TooFew) {
            if matches!(case, Case::Resolved | Case::Earlier) {
                m.record_output(0, &lease, 1, &rng.bytes()).await;
                m.invalid(0, fail_from_step(&text, 1)).await;
            }
            if matches!(case, Case::Earlier) {
                m.open_step(0, &lease, 2, false, &rng.bytes()).await;
            }
            let cmd = Command::BeginStep {
                lease: text.clone(),
                position: 1,
                name: "wrong".into(),
                once: false,
                input: None,
                sleep_seconds: None,
                sleep_until: None,
                timeout_seconds: None,
            };
            m.failed(
                0,
                &lease,
                cmd,
                run_error(
                    Some("ironflowx.step_order"),
                    r#"step 1 is "step-1", not "wrong""#,
                    reference,
                ),
            )
            .await;
        } else {
            m.failed(
                0,
                &lease,
                complete(&text, 0, b"null"),
                run_error(
                    Some("ironflowx.step_order"),
                    r#"the code completed after 0 steps, but step 1 "step-1" was begun"#,
                    reference,
                ),
            )
            .await;
        }
    }
}

async fn retry_and_replay(m: &mut Model, rng: &mut Seed) {
    let pair = ["retry@v1"];
    m.put(def("retry", "v1", &[])).await;
    m.start("retry", &rng.bytes(), None).await;
    let first = m.claim(0, &pair).await.unwrap();
    let text = first.to_string();
    let output = rng.bytes();
    m.open_step(0, &first, 1, false, &rng.bytes()).await;
    m.record_output(0, &first, 1, &output).await;
    m.answered(
        0,
        complete_step(&text, 1, &rng.bytes()),
        Answer::StepCompleted {
            output: output.clone(),
        },
    )
    .await;
    m.open_step(0, &first, 2, false, &rng.bytes()).await;
    m.released(0, &first).await;
    m.clock.set(plus(m.now(), 1));
    check_over(
        m,
        0,
        &first,
        Over::Released(m.run(first.run).due_at.unwrap()),
    )
    .await;

    let lease = m.claim(1, &pair).await.unwrap();
    check_fence(m, 1, &text, ErrorKind::Conflict, STALE).await;
    let text = lease.to_string();
    m.answered(
        1,
        begin(&text, 1, true, &rng.bytes()),
        Answer::StepBegun(Begun::Completed { output }),
    )
    .await;
    m.invalid(1, complete_step(&text, 2, b"null")).await;
    m.invalid(1, fail_step(&text, 2, true)).await;
    m.open_step(1, &lease, 2, true, &rng.bytes()).await;
    let error = run_error(None, "step could not finish", Some(step_ref(2)));
    let lost = plus(m.now(), LEASE_MS);
    m.clock.set(lost);
    let lease = m.claim(2, &pair).await.unwrap();
    m.open_step(2, &lease, 2, false, &rng.bytes()).await;
    let text = lease.to_string();
    let due = m
        .retried(
            2,
            &lease,
            RetryTarget::Step(2),
            fail_step(&text, 2, false),
            error.clone(),
        )
        .await;
    m.clock.step(-4_000);
    check_over(m, 2, &lease, Over::Retried(RetryTarget::Step(2), due)).await;
    m.clock.set(plus(due, -1));
    assert!(m.claim(0, &pair).await.is_none());
    m.clock.set(due);
    let lease = m.claim(0, &pair).await.unwrap();
    let text = lease.to_string();
    m.open_step(0, &lease, 2, false, &rng.bytes()).await;
    m.record_step_error(0, &lease, 2, fail_step(&text, 2, false), error.clone())
        .await;
    m.answered(
        0,
        begin(&text, 2, false, &rng.bytes()),
        Answer::StepBegun(Begun::Failed {
            error: error.clone(),
        }),
    )
    .await;
    m.answered(
        0,
        complete_step(&text, 2, &rng.bytes()),
        Answer::StepFailed {
            error: error.clone(),
        },
    )
    .await;

    // The step failure reset earlier losses. Lose a lease again so the body retry must
    // clear its own nonzero count.
    m.clock.set(plus(m.now(), LEASE_MS));
    let lease = m.claim(0, &pair).await.unwrap();
    let text = lease.to_string();
    let body = run_error(Some("body"), "body could not finish", None);
    let due = m
        .retried(
            0,
            &lease,
            RetryTarget::Body,
            fail_body(&text, false),
            body.clone(),
        )
        .await;
    m.clock.set(plus(due, -1));
    check_over(m, 0, &lease, Over::Retried(RetryTarget::Body, due)).await;
    assert!(m.claim(1, &pair).await.is_none());
    m.clock.set(due);
    let lease = m.claim(1, &pair).await.unwrap();
    let text = lease.to_string();
    let end = m.failed(1, &lease, fail_body(&text, false), body).await;
    check_over(m, 1, &lease, Over::Ended(&end)).await;
    m.answered(1, fail_step(&text, 2, true), Answer::StepFailed { error })
        .await;
}

/// Ask the rule with fixed draws to pin the policy's delay independently of the writer's
/// random draw. The recorded retries use a requested minimum that dominates jitter.
fn check_retry_draws(m: &Model, who: usize, lease: &Lease, delays: [i64; 3]) {
    use ironflowx_core::SequencedTime;
    use ironflowx_execution::{Draws, Entry, decide};

    let mut cmd = fail_step(&lease.to_string(), 1, false);
    if let Command::FailStep {
        retry_after_seconds,
        ..
    } = &mut cmd
    {
        *retry_after_seconds = None;
    }
    let conn = m.ledger.store.lock().unwrap();
    let at = SequencedTime::from_event_clock(m.now());
    let open = SequencedTime::from_event_clock(m.opened);
    for (draw, delay) in [0, 32_768, u16::MAX].into_iter().zip(delays) {
        let due_at = plus(m.now(), delay);
        let draws = Draws {
            run_ids: &mut std::iter::empty(),
            retry_jitter: &mut std::iter::once(draw),
        };
        let (answer, entries, events) =
            decide(&ReadStore(&conn), &cmd, &attributed(who), at, open, draws)
                .unwrap()
                .into_parts();
        let error = run_error(None, "step could not finish", Some(step_ref(1)));
        assert_eq!(
            answer,
            Answer::Retried { due_at },
            "RUN-9/10 retry draw {draw}"
        );
        assert_eq!(
            entries,
            [Entry::RetryScheduled {
                run: lease.run,
                error,
                due_at
            }]
        );
        assert!(events.is_empty(), "a retry does not end the run");
    }
}

async fn jitter_and_attempts(m: &mut Model, rng: &mut Seed) {
    let pair = ["jitter@v1"];
    m.put(def("jitter", "v1", &[])).await;
    m.start("jitter", &rng.bytes(), None).await;
    let lease = m.claim(0, &pair).await.unwrap();
    m.open_step(0, &lease, 1, false, &rng.bytes()).await;
    check_retry_draws(m, 0, &lease, [900, 1_000, 1_099]);

    // Reclaim, release and reclaim again without spending the step's first attempt.
    m.clock.set(plus(m.now(), LEASE_MS));
    let lease = m.claim(1, &pair).await.unwrap();
    m.open_step(1, &lease, 1, false, &rng.bytes()).await;
    m.released(1, &lease).await;
    let lease = m.claim(2, &pair).await.unwrap();
    m.open_step(2, &lease, 1, false, &rng.bytes()).await;
    let error = run_error(None, "step could not finish", Some(step_ref(1)));
    let cmd = fail_step(&lease.to_string(), 1, false);
    let due = m.retried(2, &lease, RetryTarget::Step(1), cmd, error).await;
    m.clock.set(due);
    let lease = m.claim(2, &pair).await.unwrap();
    m.open_step(2, &lease, 1, false, &rng.bytes()).await;

    // Attempt two has a 2 s base doubled to 4 s, capped at 3 s by the current definition.
    // The old definition would exhaust the step at attempt two. The run stays on v1.
    m.put(Definition {
        max_attempts: Some(3),
        first_delay_seconds: Some(2),
        max_delay_seconds: Some(3),
        ..def("jitter", "v2", &[])
    })
    .await;
    assert_eq!(
        m.ledger.get_function("jitter").await.as_ref(),
        Ok(&m.functions["jitter"]),
    );
    check_retry_draws(m, 2, &lease, [2_700, 3_000, 3_299]);
    m.clock.set(plus(m.now(), LEASE_MS));
    let lease = m.claim(2, &pair).await.unwrap();
    m.open_step(2, &lease, 1, false, &rng.bytes()).await;
    m.record_output(2, &lease, 1, &rng.bytes()).await;

    // Explicit final report spends one attempt and keeps the execution live.
    m.open_step(2, &lease, 2, false, &rng.bytes()).await;
    let error = run_error(None, "step could not finish", Some(step_ref(2)));
    m.record_step_error(2, &lease, 2, fail_step(&lease.to_string(), 2, true), error)
        .await;
    let end = m.finished(2, &lease, &rng.bytes()).await;
    check_over(m, 2, &lease, Over::Ended(&end)).await;
}

fn unknown_outcome(position: u32) -> RunError {
    let step = step_ref(position);
    let message = format!(
        "step {position} {:?} is once, and an earlier execution began it with no outcome recorded",
        step.name,
    );
    run_error(Some("ironflowx.unknown_outcome"), &message, Some(step))
}

async fn once_and_named_failure(m: &mut Model, rng: &mut Seed) {
    let pair = ["once@v1"];
    m.put(def("once", "v1", &[])).await;
    for abandoned in [true, false] {
        m.start("once", &rng.bytes(), None).await;
        let first = m.claim(1, &pair).await.unwrap();
        m.open_step(1, &first, 1, true, &rng.bytes()).await;
        let (who, lease, cmd, error) = if abandoned {
            m.clock.set(plus(m.now(), LEASE_MS));
            let lease = m.claim(2, &pair).await.unwrap();
            let cmd = begin(&lease.to_string(), 1, false, &rng.bytes());
            let error = unknown_outcome(1);
            (2, lease, cmd, error)
        } else {
            let cmd = fail_step(&first.to_string(), 1, false);
            let error = run_error(None, "step could not finish", Some(step_ref(1)));
            (1, first, cmd, error)
        };
        m.record_step_error(who, &lease, 1, cmd, error.clone())
            .await;
        m.clock.set(plus(m.now(), LEASE_MS));
        let lease = m.claim((who + 1) % 3, &pair).await.unwrap();
        let who = (who + 1) % 3;
        let text = lease.to_string();
        m.answered(
            who,
            begin(&text, 1, false, b"null"),
            Answer::StepBegun(Begun::Failed {
                error: error.clone(),
            }),
        )
        .await;
        m.failed(who, &lease, fail_from_step(&text, 1), error).await;
    }
}

async fn heartbeat_and_fence(m: &mut Model, rng: &mut Seed) {
    let pair = ["fence@v1"];
    m.put(def("fence", "v1", &[])).await;
    for _ in 0..3 {
        m.start("fence", &rng.bytes(), None).await;
    }
    let first = m.claim_with(0, &pair, 11).await.unwrap();
    let second = m.claim(0, &pair).await.unwrap();
    let other = m.claim(1, &pair).await.unwrap();
    let text = first.to_string();
    let second_text = second.to_string();
    let other_text = other.to_string();
    check_fence(m, 1, "not-a-lease", ErrorKind::NotFound, None).await;
    check_fence(m, 0, UNKNOWN_LEASE, ErrorKind::NotFound, None).await;
    check_fence(m, 1, &text, ErrorKind::Conflict, FOREIGN).await;
    for denied in ["not-a-lease", UNKNOWN_LEASE, &text] {
        for cmd in invalid_lease_commands(denied) {
            m.invalid(1, cmd).await;
        }
    }
    m.invalid(0, heartbeat(&[])).await;
    m.invalid(0, heartbeat(&[&text, &text])).await;
    m.clock.set(plus(m.now(), 11_010));
    let deadline = plus(m.now(), LEASE_MS);
    m.answered(
        0,
        heartbeat(&[&text, UNKNOWN_LEASE, &other_text, &second_text]),
        Answer::Renewed(vec![
            Ok(plus(deadline, 1_000)),
            Err(lease_refusal(ErrorKind::NotFound, None)),
            Err(lease_refusal(ErrorKind::Conflict, FOREIGN)),
            Ok(deadline),
        ]),
    )
    .await;
    m.renew(&first);
    m.renew(&second);
    m.committed(0, &[Kind::LeaseRenewed, Kind::LeaseRenewed], vec![]);
    m.check_run(first.run).await;
    let taken = m.claim(2, &pair).await.unwrap();
    assert_eq!(taken.run, other.run);
    check_fence(m, 1, &other_text, ErrorKind::Conflict, STALE).await;
    check_fence(m, 2, &other_text, ErrorKind::Conflict, STALE).await;
    for cmd in invalid_lease_commands(&other_text) {
        m.invalid(2, cmd).await;
    }
    let body = run_error(Some("body"), "body could not finish", None);
    m.open_step(2, &taken, 1, false, &rng.bytes()).await;
    m.failed(2, &taken, fail_body(&taken.to_string(), true), body)
        .await;
}

async fn clock_and_losses(mut m: Model, rng: &mut Seed) -> Model {
    let pair = ["loss@v1"];
    m.put(def("loss", "v1", &[])).await;
    let id = m.start("loss", &rng.bytes(), None).await;
    let mut who = usize::try_from(rng.pick(3)).unwrap();
    let mut lease = m.claim_with(who, &pair, 17).await.unwrap();
    assert_eq!(lease.run, id);
    m.clock.set(plus(m.now(), 16_999));
    assert!(m.claim((who + 1) % 3, &pair).await.is_none());
    m = m.reopen(false).await;
    m.clock.step(16_999);
    assert!(m.claim((who + 1) % 3, &pair).await.is_none());
    m = m.reopen(false).await;
    m.clock.step(16_999);
    assert!(m.claim((who + 1) % 3, &pair).await.is_none());
    m.clock.set(plus(m.now(), 1));
    for loss in 1..=9 {
        who = (who + 1) % 3;
        lease = m.claim(who, &pair).await.unwrap();
        if loss == 2 {
            m.clock.set(plus(m.now(), LEASE_MS + 1_000));
            m.put(def("clock-marker", "v1", &[])).await;
            m.clock.step(-1_000);
            m = m.reopen(false).await;
            m.clock.set(plus(m.opened, LEASE_MS - 1));
            assert!(m.claim((who + 1) % 3, &pair).await.is_none());
            m.clock.set(m.opened);
        }
        m.clock.set(plus(m.now(), LEASE_MS));
    }
    let next = m.start("loss", &rng.bytes(), None).await;
    assert_eq!(m.claim((who + 1) % 3, &pair).await.unwrap().run, next);
    let r = m.run(id);
    let end = RunEnd {
        run: id,
        status: Status::Failed,
        error: r.error.clone(),
    };
    m.answered(
        who,
        complete(&lease.to_string(), 0, b"null"),
        Answer::RunEnded(end),
    )
    .await;

    // This deadline reaches the indexed far-deadline branch during both rebuild reads.
    m.put(def("far", "v1", &[])).await;
    let far = m.start("far", &rng.bytes(), None).await;
    assert_eq!(m.claim_with(0, &["far@v1"], 900).await.unwrap().run, far);
    m
}

/// A fire by `who` with a limit of 1 to 3, after the clock moves forward onto `next`, a
/// millisecond before it (TMR-031), or by up to 15 seconds.
async fn fire_near(m: &mut Model, who: usize, next: Option<Timestamp>, rng: &mut Seed) {
    let now = m.now();
    let to = match (next, rng.pick(3)) {
        (Some(deadline), 0) => deadline,
        (Some(deadline), 1) => plus(deadline, -1),
        _ => plus(now, i64::try_from(rng.pick(15_001)).unwrap()),
    };
    m.clock.step(to.as_millis() - m.clock.now().as_millis());
    // Every run at the fire's time first, so what the fire takes was read as due.
    m.settle().await;
    let limit = 1 + u16::try_from(rng.pick(3)).unwrap();
    m.fire(who, FireLimit::new(limit).unwrap()).await;
}

/// A generated client makes progress on one of several runs or tries an old lease. The state
/// guides which requests it can make, so a seed reaches more than a stream of invalid requests.
/// It also forks and relabels any run of the case, in whatever state it is, and moves the
/// function between two labels, so relabels and the `next`s that suggest them meet runs in every
/// state.
async fn walk(mut m: Model, rng: &mut Seed) -> Model {
    const LABELS: [&str; 2] = ["v1", "v2"];
    // Its runs time out from the start: a run timeout a later put may change or drop.
    let walk = def("walk", "v1", &[]);
    m.put(Definition {
        run_timeout_seconds: Some(8),
        step_timeout_seconds: None,
        ..walk
    })
    .await;
    let mut leases = Vec::new();
    for _ in 0..48 {
        // Every new `next` the last command left is sent at once, from the state it came from:
        // the walk guides itself by the state, so nothing it does depends on a run staying put.
        m.send_nexts().await;
        m.clock
            .step(i64::try_from(rng.pick(22_001)).unwrap() - 11_000);
        m.settle().await;
        let who = usize::try_from(rng.pick(3)).unwrap();
        let label = LABELS[usize::try_from(rng.pick(2)).unwrap()];
        match rng.pick(11) {
            0 => {
                m.start("walk", &rng.bytes(), None).await;
            }
            // A reopen, with read.db deleted one time in two: no deadline or due time moves
            // (TMR-6), and every run reads as before.
            10 => {
                m = m.reopen(rng.pick(2) == 0).await;
                m.settle().await;
            }
            1 => {
                let pairs: &[&str] = match rng.pick(3) {
                    0 => &["walk@v1"],
                    1 => &["walk@v2"],
                    _ => &["walk@v1", "walk@v2"],
                };
                if let Some(lease) = m.claim(who, pairs).await {
                    leases.push((who, lease));
                }
            }
            2 => {
                let index = usize::try_from(rng.pick(u64::try_from(m.runs.len()).unwrap()));
                let source = m.runs[index.unwrap()].id;
                let past = u64::from(m.run(source).steps) + 1;
                let from_step = match rng.pick(8) {
                    0 => 0,
                    1 => MAX_STEPS + 2,
                    _ => 1 + u32::try_from(rng.pick(past)).unwrap(),
                };
                let code = (rng.pick(3) > 0).then_some(label);
                m.fork(who, source, from_step, code, None).await;
            }
            3 => {
                let index = usize::try_from(rng.pick(u64::try_from(m.runs.len()).unwrap()));
                let run = m.runs[index.unwrap()].id;
                let code = if rng.pick(10) == 0 { "no label" } else { label };
                m.relabel(who, run, code, rng.pick(2) == 0).await;
            }
            4 => {
                // A run timeout of 1 to 20 seconds, or none: clock steps of up to 11 seconds
                // reach it within a few commands.
                let run_timeout_seconds =
                    (rng.pick(3) > 0).then(|| 1 + u32::try_from(rng.pick(20)).unwrap());
                let walk = def("walk", label, &[]);
                m.put(Definition {
                    run_timeout_seconds,
                    step_timeout_seconds: None,
                    ..walk
                })
                .await;
            }
            5 => {
                // The walk's clock wanders, so a fire moves it forward: onto the next deadline, a
                // millisecond before it (TMR-031), or by up to 15 seconds.
                let now = m.now();
                let next = m
                    .runs
                    .iter()
                    .filter(|run| run.ended_at.is_none())
                    .filter_map(|run| run.deadline)
                    .filter(|&deadline| deadline > now)
                    .min();
                fire_near(&mut m, who, next, rng).await;
            }
            _ if leases.is_empty() => {}
            _ => {
                let index =
                    usize::try_from(rng.pick(u64::try_from(leases.len()).unwrap())).unwrap();
                let (owner, lease) = &leases[index];
                let run = m.run(lease.run);
                let text = lease.to_string();
                if run.execution != lease.execution {
                    m.refused(who, release(&text), ErrorKind::Conflict, STALE)
                        .await;
                } else if *owner != who {
                    m.refused(who, release(&text), ErrorKind::Conflict, FOREIGN)
                        .await;
                } else if run.relabelled {
                    // OPR-8: a relabel ended this execution, so even its release is over.
                    m.over(who, release(&text)).await;
                } else if run.status == Status::Queued
                    && m.steps
                        .get(&(lease.run, run.steps))
                        .is_some_and(|step| step.sleep_until.is_some())
                {
                    // TMR-001: its sleep ended this execution: a begin is over, and a release
                    // answers the sleep's due time and appends nothing.
                    let (due_at, next) = (run.due_at.unwrap(), run.steps + 1);
                    m.over(who, begin(&text, next, false, b"null")).await;
                    m.answered(who, release(&text), Answer::Released { due_at })
                        .await;
                } else if run.status == Status::Running {
                    let position = run.steps;
                    let open = run.step.is_some();
                    if open {
                        let step = &m.steps[&(lease.run, position)];
                        if step.execution != lease.execution {
                            if step.sleep_until.is_some() {
                                m.woke(who, lease, position, rng).await;
                            } else if step.once {
                                let error = unknown_outcome(position);
                                let cmd = begin(&text, position, false, &rng.bytes());
                                m.record_step_error(who, lease, position, cmd, error).await;
                            } else {
                                m.open_step(who, lease, position, true, &rng.bytes()).await;
                            }
                            continue;
                        }
                    }
                    match (open, rng.pick(4)) {
                        (_, 0) => m.released(who, lease).await,
                        (true, 1) => {
                            let error =
                                run_error(None, "step could not finish", Some(step_ref(position)));
                            let cmd = fail_step(&text, position, true);
                            m.record_step_error(who, lease, position, cmd, error).await;
                        }
                        (true, _) => m.record_output(who, lease, position, &rng.bytes()).await,
                        (false, 1) => {
                            m.finished(who, lease, &rng.bytes()).await;
                        }
                        (false, 2) => m.sleep_any(who, lease, position + 1, rng).await,
                        (false, _) => {
                            m.open_step(who, lease, position + 1, rng.pick(2) == 0, &rng.bytes())
                                .await
                        }
                    }
                }
            }
        }
    }
    m.send_nexts().await;
    m.past_reopen();
    m
}

/// Every timer together (#364), for TMR-1 to TMR-6 and step timeouts' TMR-3 (#361): runs of a
/// function with a step timeout of 1 to 20 seconds and a run timeout of 20 to 80, which a put may
/// change or drop between begins, and three attempts. Executions holding 10 second leases begin,
/// sleep, complete and release steps, and the clock moves; fires come at random, with a limit of
/// 1 to 3, moved onto the next effective step deadline or run deadline, a millisecond before it,
/// or by up to 15 seconds, and one fire in four is followed by a reopen in its millisecond, which
/// deletes read.db one time in two. A later claim wakes a sleep.
/// A fire times out an open step on its first or second attempt, which is retried, or on its
/// third, or a once step on any (one begin in four is once), which fails for good, the run queued
/// due now (#362). Either way its execution is over: every call it makes answers `Conflict`,
/// "this execution timed out", and appends nothing, until the next claim takes the run, but a
/// report of the step a final timeout failed, or of a step recorded earlier, which answers that
/// step's outcome; once the run has ended, its calls answer as after any end. Owner 2 only fires,
/// so the store check can tell its entries from an execution's.
async fn timers(mut m: Model, rng: &mut Seed) -> Model {
    // A default of 1 to 20 seconds, or none; a begin's own of 1 to 40, 0 (none) or absent, so
    // either may be the lower, or the only one. A run timeout of 20 to 80 seconds one time in
    // three.
    let tick = |rng: &mut Seed| Definition {
        step_timeout_seconds: (rng.pick(4) != 0).then(|| 1 + u32::try_from(rng.pick(20)).unwrap()),
        run_timeout_seconds: (rng.pick(3) == 0).then(|| 20 + u32::try_from(rng.pick(61)).unwrap()),
        max_attempts: Some(3),
        ..def("tick", "v1", &[])
    };
    let own = |rng: &mut Seed| match rng.pick(4) {
        0 => None,
        1 => Some(0),
        _ => Some(1 + u32::try_from(rng.pick(40)).unwrap()),
    };
    let first = Definition {
        step_timeout_seconds: Some(1 + u32::try_from(rng.pick(20)).unwrap()),
        ..tick(rng)
    };
    m.put(first).await;
    let mut leases: Vec<(usize, Lease)> = Vec::new();
    for _ in 0..60 {
        // A clock step is a command of its own: every run is checked at its new time, so a sleep
        // or a retry delay come due, or a deadline passed, is read before anything acts on it.
        m.clock.step(i64::try_from(rng.pick(4_001)).unwrap());
        m.settle().await;
        let who = usize::try_from(rng.pick(2)).unwrap();
        match rng.pick(11) {
            0 => {
                m.start("tick", &rng.bytes(), None).await;
            }
            1 | 2 => {
                if let Some(lease) = m.claim(who, &["tick@v1", "tick@v2"]).await {
                    leases.push((who, lease));
                }
            }
            3 => m.put(tick(rng)).await,
            // A relabel of any run of the case, which ends an execution that holds it, an open
            // timed step's deadline with it (OPR-8, D175), but for `if_unheld` while it is held.
            10 => {
                let ticks: Vec<_> = m.runs.iter().filter(|run| run.function == "tick").collect();
                if !ticks.is_empty() {
                    let index = usize::try_from(rng.pick(u64::try_from(ticks.len()).unwrap()));
                    let run = ticks[index.unwrap()].id;
                    let code = ["v1", "v2"][usize::try_from(rng.pick(2)).unwrap()];
                    m.relabel(who, run, code, rng.pick(2) == 0).await;
                }
            }
            4 | 5 => {
                let now = m.now();
                let deadlines = m
                    .runs
                    .iter()
                    .filter(|run| run.ended_at.is_none())
                    .filter_map(|run| run.deadline);
                let next = m
                    .runs
                    .iter()
                    .filter_map(|run| m.step_due(run, time(i64::MIN)))
                    .map(|(_, effective)| effective)
                    .chain(deadlines)
                    .filter(|&effective| effective > now)
                    .min();
                fire_near(&mut m, 2, next, rng).await;
                // A reopen in the fire's millisecond, which must not move what it fired, nor any
                // deadline or due time (TMR-6).
                if rng.pick(4) == 0 {
                    m = m.reopen(rng.pick(2) == 0).await;
                    m.settle().await;
                }
            }
            _ if leases.is_empty() => {}
            _ => {
                // Mostly a lease of the execution that holds its run, timed out or not.
                let current: Vec<_> = leases
                    .iter()
                    .filter(|(_, lease)| m.run(lease.run).execution == lease.execution)
                    .collect();
                let pool = if current.is_empty() || rng.pick(4) == 0 {
                    leases.iter().collect()
                } else {
                    current
                };
                let index = usize::try_from(rng.pick(u64::try_from(pool.len()).unwrap())).unwrap();
                let (owner, lease) = *pool[index];
                let run = m.run(lease.run);
                let text = lease.to_string();
                let position = run.steps;
                if run.execution != lease.execution {
                    m.refused(owner, release(&text), ErrorKind::Conflict, STALE)
                        .await;
                } else if run.ended_at.is_some() {
                    // A run timeout, or a completion, ended the run, its step timed out or not:
                    // the timed-out mark no longer picks the answer, the end does (D176).
                    let (status, error) = (run.status, run.error.clone());
                    let end = Answer::RunEnded(RunEnd {
                        run: lease.run,
                        status,
                        error,
                    });
                    m.answered(owner, complete(&text, position, b"null"), end)
                        .await;
                    m.over(owner, release(&text)).await;
                } else if run.timed_out {
                    // A final timeout recorded the step's failure, which its reports answer.
                    let failed = m.steps[&(lease.run, position)].error.clone();
                    let pick = rng.pick(8);
                    // A report of a step recorded earlier answers its outcome (TMR-3).
                    if pick == 7 && position > 1 {
                        let earlier = 1 + u32::try_from(rng.pick(u64::from(position - 1))).unwrap();
                        let step = &m.steps[&(lease.run, earlier)];
                        let answer = match (&step.output, &step.error) {
                            (Some(output), _) => Answer::StepCompleted {
                                output: output.clone(),
                            },
                            (None, Some(error)) => Answer::StepFailed {
                                error: error.clone(),
                            },
                            (None, None) => unreachable!("a step before the last is recorded"),
                        };
                        let cmd = if rng.pick(2) == 0 {
                            complete_step(&text, earlier, b"null")
                        } else {
                            fail_step(&text, earlier, false)
                        };
                        m.appends_nothing(owner, cmd, Ok(answer)).await;
                        continue;
                    }
                    if let (Some(error), 1 | 2) = (failed, pick) {
                        let cmd = if pick == 1 {
                            complete_step(&text, position, b"null")
                        } else {
                            fail_step(&text, position, false)
                        };
                        m.appends_nothing(owner, cmd, Ok(Answer::StepFailed { error }))
                            .await;
                        continue;
                    }
                    let cmd = match pick {
                        0 => begin(&text, position, false, b"null"),
                        1 => complete_step(&text, position, b"null"),
                        2 => fail_step(&text, position, false),
                        3 => complete(&text, position, b"null"),
                        4 => fail_body(&text, false),
                        5 => release(&text),
                        _ => {
                            let refused = lease_refusal(ErrorKind::Conflict, TIMED_OUT_HINT);
                            let beat = Answer::Renewed(vec![Err(refused)]);
                            m.appends_nothing(owner, heartbeat(&[&text]), Ok(beat))
                                .await;
                            continue;
                        }
                    };
                    m.timed_out_refused(owner, cmd).await;
                } else if run.status == Status::Running {
                    let open = run.step.is_some();
                    if open && m.steps[&(lease.run, position)].execution != lease.execution {
                        if m.steps[&(lease.run, position)].sleep_until.is_some() {
                            m.woke(owner, &lease, position, rng).await;
                            continue;
                        }
                        if m.steps[&(lease.run, position)].once {
                            let error = unknown_outcome(position);
                            let cmd = begin(&text, position, false, &rng.bytes());
                            m.record_step_error(owner, &lease, position, cmd, error)
                                .await;
                            continue;
                        }
                        let timeout = own(rng);
                        m.open_step_timed(owner, &lease, position, false, &rng.bytes(), timeout)
                            .await;
                        continue;
                    }
                    match (open, rng.pick(8)) {
                        (_, 0) => m.released(owner, &lease).await,
                        (true, 1 | 2) => {
                            m.record_output(owner, &lease, position, &rng.bytes()).await;
                        }
                        // A reported failure retries a step with attempts left, as a timeout does.
                        (true, 3)
                            if !m.steps[&(lease.run, position)].once
                                && m.steps[&(lease.run, position)].failures + 1
                                    < m.functions["tick"].definition.max_attempts.unwrap() =>
                        {
                            let error =
                                run_error(None, "step could not finish", Some(step_ref(position)));
                            let (target, cmd) = (
                                RetryTarget::Step(position),
                                fail_step(&text, position, false),
                            );
                            m.retried(owner, &lease, target, cmd, error).await;
                        }
                        // The open step is left to run on, for a fire to find.
                        (true, _) => {}
                        (false, 1) => {
                            m.finished(owner, &lease, &rng.bytes()).await;
                        }
                        (false, 2 | 3) => m.sleep_any(owner, &lease, position + 1, rng).await,
                        (false, _) => {
                            let (next, timeout, once) = (position + 1, own(rng), rng.pick(4) == 0);
                            m.open_step_timed(owner, &lease, next, once, &rng.bytes(), timeout)
                                .await;
                        }
                    }
                }
            }
        }
    }
    m.past_reopen();
    m
}

/// OPR-13 and OPR-8: an explanation suggests a relabel of a run on an old label, waiting or with
/// its lease lapsed to the millisecond. Before it is sent, a claim takes the run, its holder
/// renews it, or neither. An execution that holds the run when the relabel arrives keeps it; one
/// the relabel ended answers as after a release, but for `ReleaseRun`.
async fn relabel_race(mut m: Model, rng: &mut Seed) -> Model {
    m.put(def("race", "r0", &[])).await;
    for round in 0..6 {
        let (old, new) = (format!("r{round}"), format!("r{}", round + 1));
        let (old_pair, new_pair) = (format!("race@{old}"), format!("race@{new}"));
        // Every other subject is a fork of a run that completed, carrying its step 1.
        let id = m.start("race", &rng.bytes(), None).await;
        let (id, step) = if round % 2 == 0 {
            let lease = m.claim(0, &[&old_pair]).await.unwrap();
            m.open_step(0, &lease, 1, false, &rng.bytes()).await;
            m.record_output(0, &lease, 1, &rng.bytes()).await;
            m.finished(0, &lease, &rng.bytes()).await;
            (m.fork(1, id, 2, None, None).await.unwrap(), 2)
        } else {
            (id, 1)
        };
        let lease = m.claim(0, &[&old_pair]).await.unwrap();
        assert_eq!(lease.run, id);
        m.open_step(0, &lease, step, false, &rng.bytes()).await;
        m.record_output(0, &lease, step, &rng.bytes()).await;
        // A lost lease, which the relabel sets back to 0 (RUN-9).
        m.clock.set(Model::due(m.run(id), m.opened).unwrap());
        let lease = m.claim(0, &[&old_pair]).await.unwrap();
        // Each round one of the six ways: lapsed then claimed, renewed, protected by a reopen or
        // left; waiting then claimed or left.
        let (lapsed, way) = [
            (true, 0),
            (true, 1),
            (true, 2),
            (true, 3),
            (false, 0),
            (false, 3),
        ][round];
        if lapsed {
            let at = Model::due(m.run(id), m.opened).unwrap();
            m.clock.set(at);
        } else {
            m.released(0, &lease).await;
        }
        // The put's checks found the explanation suggests exactly this relabel (`Model::nexts`).
        m.put(def("race", &new, &[])).await;
        // The suggestion is read from `ExplainRun` before anything else happens to the run, and
        // is the swept explanation at the model's time, scope included.
        let (explanation, now) = m.ledger.explain(&id.to_string()).await.unwrap();
        m.settle().await;
        m.as_swept(id, &explanation, now);
        let suggested = explanation
            .next
            .iter()
            .map(|next| (next.operation, next.request.clone()))
            .collect::<Vec<_>>();
        let request = format!(r#"{{"run_id":"{id}","code":"{new}","if_unheld":true}}"#);
        assert_eq!(
            suggested,
            [("RelabelRun", request)],
            "OPR-13 the suggested relabel"
        );
        // Then a claim takes the run, its holder renews it, a reopen protects its lapsed lease
        // again (RUN-18), or none of these; the relabel the explanation suggested follows, and
        // `relabelled` has whoever holds the run heartbeat first (OPR-13).
        let holder = match way {
            0 => m.claim(1, &[&old_pair]).await.map(|taken| (1, taken)),
            1 if lapsed => {
                let beat = heartbeat(&[&lease.to_string()]);
                let deadline = plus(m.now(), LEASE_MS);
                m.answered(0, beat, Answer::Renewed(vec![Ok(deadline)]))
                    .await;
                m.renew(&lease);
                m.committed(0, &[Kind::LeaseRenewed], vec![]);
                m.check_run(id).await;
                Some((0, lease))
            }
            2 if lapsed => {
                m = m.reopen(false).await;
                m.check_run(id).await;
                Some((0, lease))
            }
            _ => None,
        };
        let result = m.send(2, relabel_cmd(id, &new, true)).await;
        if let Some((who, held)) = holder {
            m.relabelled(2, id, &new, true, result).await;
            m.finished(who, &held, &rng.bytes()).await;
            continue;
        }
        m.relabelled(2, id, &new, true, result).await;
        if lapsed {
            check_over(&m, 0, &lease, Over::Relabelled).await;
        }
        assert!(m.claim(1, &[&old_pair]).await.is_none());
        let taken = m.claim(1, &[&new_pair]).await.unwrap();
        check_fence(&m, 0, &lease.to_string(), ErrorKind::Conflict, STALE).await;
        m.finished(1, &taken, &rng.bytes()).await;
    }
    let ended = m.runs.last().unwrap().id;
    m.relabel(0, ended, "r0", false).await;
    m
}

/// One run in each of the seven situations an explanation names, made here when the case left
/// none, forked from a step it allows or the one past it and relabelled, with or without
/// `if_unheld`, at the end of a case, when no scripted step follows that a moved run would upset.
async fn every_state(m: &mut Model, rng: &mut Seed) {
    let pair = ["every@v1"];
    m.put(def("every", "v1", &[])).await;
    m.put(def("lapse", "v1", &[])).await;
    // Lapsed first, of its own function, so no later claim takes it: the clock passes its
    // lease's length before the rest are made.
    m.start("lapse", &rng.bytes(), None).await;
    let lapsing = m.claim(0, &["lapse@v1"]).await.unwrap();
    m.open_step(0, &lapsing, 1, false, &rng.bytes()).await;
    m.clock
        .set(Model::due(m.run(lapsing.run), m.opened).unwrap());
    for end in [Status::Completed, Status::Failed] {
        m.start("every", &rng.bytes(), None).await;
        let lease = m.claim(1, &pair).await.unwrap();
        let text = lease.to_string();
        let body = run_error(Some("body"), "body could not finish", None);
        if end == Status::Completed {
            m.finished(1, &lease, &rng.bytes()).await;
        } else {
            m.failed(1, &lease, fail_body(&text, true), body).await;
        }
    }
    m.start("every", &rng.bytes(), None).await;
    let retried = m.claim(2, &pair).await.unwrap();
    let body = run_error(Some("body"), "body could not finish", None);
    let cmd = fail_body(&retried.to_string(), false);
    m.retried(2, &retried, RetryTarget::Body, cmd, body).await;
    m.start("every", &rng.bytes(), None).await;
    m.claim(2, &pair).await.unwrap();
    // Sleeping: queued, due ahead, as the retried run is, but by a sleep.
    m.start("every", &rng.bytes(), None).await;
    let sleeping = m.claim(2, &pair).await.unwrap();
    m.slept(2, &sleeping, 1, 3600).await;
    m.start("every", &rng.bytes(), None).await;

    let now = m.now();
    let situation = |run: &Run| {
        let due = Model::due(run, m.opened).map(|due| due <= now);
        let slept = run.status == Status::Queued && run.retry.is_none() && due == Some(false);
        (run.status as u8, due, slept)
    };
    let mut picked = BTreeMap::new();
    for run in m.runs.iter().rev() {
        picked.insert(situation(run), run.id);
    }
    assert_eq!(
        picked.len(),
        7,
        "every situation is present: {:?}",
        picked.keys()
    );
    for id in picked.into_values() {
        let past = u64::from(m.run(id).steps) + 1;
        let from_step = 1 + u32::try_from(rng.pick(past)).unwrap();
        m.fork(1, id, from_step, None, None).await;
        m.relabel(2, id, "moved", rng.pick(2) == 0).await;
    }
}

/// TMR-5 and TMR-001, TMR-003, TMR-007, TMR-010: runs sleep for a random length after a
/// random number of steps. The execution is over: a begin is refused, and its release answers the
/// due time. A sleeping run may be relabelled, and a fork past its sleep is refused. Clock steps
/// of random length, landing a millisecond before the due time and on it among them, meet claims
/// that take nothing until the run is due. The execution that claims it replays its steps and
/// completes the sleep once; a fork from past the sleep carries it, and does not sleep again.
async fn sleep_and_wake(m: &mut Model, rng: &mut Seed) {
    m.put(def("nap", "v1", &[])).await;
    let pairs = ["nap@v1", "nap@v2"];
    for _ in 0..4 {
        let id = m.start("nap", &rng.bytes(), None).await;
        let lease = m.claim(0, &pairs).await.unwrap();
        assert_eq!(lease.run, id);
        let before = u32::try_from(rng.pick(3)).unwrap();
        for position in 1..=before {
            m.open_step(0, &lease, position, rng.pick(2) == 0, &rng.bytes())
                .await;
            m.record_output(0, &lease, position, &rng.bytes()).await;
        }
        let position = before + 1;
        let seconds = 1 + u32::try_from(rng.pick(30)).unwrap();
        if rng.pick(2) == 0 {
            m.slept(0, &lease, position, seconds).await;
        } else {
            let ahead = 1 + i64::try_from(rng.pick(u64::from(seconds) * 1_000)).unwrap();
            m.slept_until(0, &lease, position, plus(m.now(), ahead))
                .await;
        }
        let due = m.run(id).due_at.unwrap();
        let text = lease.to_string();
        m.over(0, begin(&text, position + 1, false, b"null")).await;
        m.answered(0, release(&text), Answer::Released { due_at: due })
            .await;
        if rng.pick(2) == 0 {
            m.relabel(1, id, "v2", rng.pick(2) == 0).await;
        }
        // Past the sleep is refused; up to it, a fork carries the steps before it.
        let from_step = 1 + u32::try_from(rng.pick(u64::from(position) + 1)).unwrap();
        let fork = m.fork(1, id, from_step, None, None).await;
        assert_eq!(fork.is_some(), from_step <= position, "TMR-007");
        // Due at once, unlike the sleeping run: claimed and finished before the clock moves.
        if let Some(fork) = fork {
            let taken = m.claim(1, &pairs).await.unwrap();
            assert_eq!(taken.run, fork);
            m.finished(1, &taken, &rng.bytes()).await;
        }
        let woken = loop {
            let left = due.as_millis() - m.now().as_millis();
            if left > 0 {
                let jump = match rng.pick(3) {
                    0 => left - 1,
                    1 => left,
                    _ => 1 + i64::try_from(rng.pick(u64::try_from(left).unwrap() * 2)).unwrap(),
                };
                m.clock.step(jump);
                m.settle().await;
            }
            if let Some(taken) = m.claim(2, &pairs).await {
                break taken;
            }
        };
        assert_eq!(woken.run, id, "the sleeping run, once due");
        let text = woken.to_string();
        for at in 1..position {
            let output = m.steps[&(id, at)].output.clone().unwrap();
            m.answered(
                2,
                begin(&text, at, false, b"null"),
                Answer::StepBegun(Begun::Completed { output }),
            )
            .await;
        }
        m.woke(2, &woken, position, rng).await;
        let carried = m.fork(1, id, position + 1, None, None).await.unwrap();
        let taken = m.claim(1, &pairs).await.unwrap();
        assert_eq!(taken.run, carried);
        for at in 1..=position {
            let output = m.steps[&(carried, at)].output.clone().unwrap();
            m.answered(
                1,
                sleep(&taken.to_string(), at, seconds),
                Answer::StepBegun(Begun::Completed { output }),
            )
            .await;
        }
        m.finished(1, &taken, &rng.bytes()).await;
        m.finished(2, &woken, &rng.bytes()).await;
    }
}

async fn successive_forks(m: &mut Model, rng: &mut Seed) {
    m.put(def("forks", "base", &[])).await;
    m.put(def("other", "v1", &[])).await;
    m.start("other", b"null", Some("other-key")).await;
    let mut source = m.start("forks", &rng.bytes(), None).await;
    let mut lease = m.claim(0, &["forks@base"]).await.unwrap();
    let mut count = 0;
    let mut statuses = [
        Status::Queued,
        Status::Running,
        Status::Completed,
        Status::Failed,
    ];
    statuses.rotate_left(usize::try_from(rng.pick(4)).unwrap());
    for (generation, status) in statuses.into_iter().enumerate() {
        // Record new outcomes between generations and vary how much history each fork carries.
        for _ in 0..=rng.pick(3) {
            count += 1;
            // Step 1 is once: every fork carries it (OPR-10).
            let once = count == 1 || rng.pick(2) == 0;
            m.open_step(0, &lease, count, once, &rng.bytes()).await;
            m.record_output(0, &lease, count, &rng.bytes()).await;
        }
        let text = lease.to_string();
        let body = run_error(Some("body"), "body could not finish", None);
        match status {
            Status::Queued => {
                m.retried(0, &lease, RetryTarget::Body, fail_body(&text, false), body)
                    .await;
            }
            Status::Running => {}
            Status::Completed => {
                m.finished(0, &lease, &rng.bytes()).await;
            }
            Status::Failed => {
                m.failed(0, &lease, fail_body(&text, true), body).await;
            }
        }
        assert_eq!(m.run(source).status, status);
        let carried = 1 + u32::try_from(rng.pick(u64::from(count))).unwrap();
        let label = format!("v{generation}");
        // The function moves to the fork's label first: a fork on another label waiting for its
        // claim would be offered a relabel the claim below would take away unsent (OPR-5).
        m.put(def("forks", &label, &[])).await;
        // A start of another function holds this key: the fork is refused and appends nothing.
        let other = m.fork(1, source, carried + 1, Some(&label), Some("other-key"));
        assert_eq!(other.await, None);
        let key = (rng.pick(2) == 0).then(|| format!("fork-{generation}"));
        let parent = source;
        let fork = m.fork(1, parent, carried + 1, Some(&label), key.as_deref());
        source = fork.await.unwrap();
        if let Some(key) = key.as_deref() {
            // A repeat from another step, and a start of the same function, answer the fork; a
            // start of another function is refused.
            let again = m.fork(1, parent, 1, Some("again"), Some(key)).await;
            assert_eq!(again, Some(source));
            assert_eq!(m.start("forks", b"null", Some(key)).await, source);
            let start = start_with("other", None, Some(key));
            m.refused(0, start, ErrorKind::Conflict, Some("use another key"))
                .await;
        }
        lease = m.claim(0, &[&format!("forks@{label}")]).await.unwrap();
        assert_eq!(lease.run, source);
        // The carried steps answer their recorded outcomes, the once step 1 among them, to the
        // fork's first execution and, after a release, to its second (OPR-7, OPR-10).
        for execution in 0..2 {
            if execution == 1 {
                m.released(0, &lease).await;
                lease = m.claim(0, &[&format!("forks@{label}")]).await.unwrap();
            }
            for position in 1..=carried {
                let output = m.steps[&(source, position)].output.clone().unwrap();
                m.answered(
                    0,
                    begin(&lease.to_string(), position, false, b"null"),
                    Answer::StepBegun(Begun::Completed { output }),
                )
                .await;
            }
        }
        count = carried;
    }
}

async fn step_limit(m: &mut Model) {
    m.put(def("limit", "v1", &[])).await;
    let id = m.start("limit", b"null", None).await;
    let lease = m.claim(0, &["limit@v1"]).await.unwrap();
    for position in 1..=1_000 {
        m.open_step(0, &lease, position, false, b"null").await;
        m.record_output(0, &lease, position, b"null").await;
    }
    // The lease lapses with all 1,000 steps recorded, and the function moves on: the explanation
    // suggests the relabel, which is sent (OPR-5).
    m.clock.set(Model::due(m.run(id), m.opened).unwrap());
    m.put(def("limit", "v2", &[])).await;
    m.send_nexts().await;
    assert_eq!(m.run(id).code, "v2", "the suggested relabel was sent");
    m.over(0, release(&lease.to_string())).await;
    let lease = m.claim(0, &["limit@v2"]).await.unwrap();
    m.failed(
        0,
        &lease,
        begin(&lease.to_string(), 1_001, false, b"null"),
        run_error(
            Some("ironflowx.too_many_steps"),
            "a run has at most 1000 steps",
            None,
        ),
    )
    .await;
    // A fork that carries all 1,000 steps, whose body then fails for good: its explanation offers
    // the fork from step 1,001, and the failed run's the fork from step 1, both sent (OPR-5).
    let carried = m.fork(1, id, 1_001, None, None).await.unwrap();
    let lease = m.claim(0, &["limit@v2"]).await.unwrap();
    assert_eq!(lease.run, carried);
    let body = run_error(Some("body"), "body could not finish", None);
    m.failed(0, &lease, fail_body(&lease.to_string(), true), body)
        .await;
    m.send_nexts().await;
}

fn setting(name: &str) -> Option<u64> {
    match std::env::var(name) {
        Ok(value) => Some(
            value
                .parse()
                .unwrap_or_else(|_| panic!("{name} must be a u64")),
        ),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => panic!("{name}: {error}"),
    }
}

#[tokio::test]
async fn seeded_execution_model() {
    let first = setting("RUN_MODEL_SEED").unwrap_or_else(|| {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    });
    let cases = setting("RUN_MODEL_CASES").unwrap_or(8);
    assert!(cases > 0, "RUN_MODEL_CASES must be positive");
    for i in 0..cases {
        let seed = first.wrapping_add(i);
        let _hint = Replay(seed);
        let mut rng = Seed(seed);
        let mut m = Model::new().await;
        // The first two families share the run/event namespace. They also leave several
        // statuses in the store for the query comparisons at the end of each case.
        creation(&mut m, &mut rng).await;
        m = walk(m, &mut rng).await;
        successive_forks(&mut m, &mut rng).await;
        let order = rng.pick(6);
        for shift in 0..6 {
            match (order + shift) % 6 {
                0 => step_order(&mut m, &mut rng).await,
                1 => retry_and_replay(&mut m, &mut rng).await,
                2 => once_and_named_failure(&mut m, &mut rng).await,
                3 => heartbeat_and_fence(&mut m, &mut rng).await,
                4 => m = relabel_race(m, &mut rng).await,
                5 => sleep_and_wake(&mut m, &mut rng).await,
                _ => unreachable!(),
            }
        }
        m = timers(m, &mut rng).await;
        jitter_and_attempts(&mut m, &mut rng).await;
        let mut m = clock_and_losses(m, &mut rng).await;
        every_state(&mut m, &mut rng).await;
        m.send_nexts().await;
        m.verify().await;
    }
}

#[tokio::test]
async fn execution_model_step_limit() {
    let mut m = Model::new().await;
    step_limit(&mut m).await;
    m.verify().await;
}

/// D175, D178: each way an execution ends with a timed step open, a release, a reported failure
/// that retries the step and a relabel, clears the step's deadline at once. The sweep after each
/// compares the run's last step with the model's before any claim could clear it instead (#364).
#[tokio::test]
async fn execution_model_each_end_clears_step_deadline() {
    let mut m = Model::new().await;
    m.put(Definition {
        step_timeout_seconds: Some(30),
        ..def("ends", "v1", &[])
    })
    .await;
    let mut leases = Vec::new();
    for _ in 0..3 {
        m.start("ends", b"null", None).await;
        let lease = m.claim(0, &["ends@v1"]).await.unwrap();
        m.open_step(0, &lease, 1, false, b"null").await;
        leases.push(lease);
    }
    m.released(0, &leases[0]).await;
    let error = run_error(None, "step could not finish", Some(step_ref(1)));
    let cmd = fail_step(&leases[1].to_string(), 1, false);
    m.retried(0, &leases[1], RetryTarget::Step(1), cmd, error)
        .await;
    m.relabel(1, leases[2].run, "v2", false).await;
    m.verify().await;
}

/// OPR-2: a reopen compares a journal's stored rows past their first page of 200: 101 claims and
/// releases give one run 203 rows, the last releases among them, before the rebuild (#364).
#[tokio::test]
async fn execution_model_reopen_compares_every_journal_row() {
    let mut m = Model::new().await;
    m.put(def("long", "v1", &[])).await;
    m.start("long", b"null", None).await;
    for _ in 0..101 {
        let lease = m.claim(0, &["long@v1"]).await.unwrap();
        m.released(0, &lease).await;
    }
    m.verify().await;
}

/// TMR-3: after a step timeout and a rebuild of read.db, the execution it ended still has a step
/// recorded earlier answered by its outcome, `CompleteStep` and `FailStep` alike, and appends
/// nothing (#364).
#[tokio::test]
async fn execution_model_timed_out_execution_reports_an_earlier_step() {
    let mut m = Model::new().await;
    m.put(Definition {
        step_timeout_seconds: Some(30),
        ..def("late", "v1", &[])
    })
    .await;
    m.start("late", b"null", None).await;
    let lease = m.claim(0, &["late@v1"]).await.unwrap();
    m.open_step(0, &lease, 1, false, b"null").await;
    m.record_output(0, &lease, 1, b"1").await;
    m.open_step(0, &lease, 2, false, b"null").await;
    m.clock.set(m.steps[&(lease.run, 2)].deadline.unwrap());
    m.fire(2, FireLimit::new(1).unwrap()).await;
    // A rebuild keeps the timed-out mark, and each journal as it was read (OPR-2).
    m = m.reopen(true).await;
    m.settle().await;
    assert!(m.run(lease.run).timed_out);
    let (text, recorded) = (
        lease.to_string(),
        Answer::StepCompleted {
            output: b"1".to_vec(),
        },
    );
    m.appends_nothing(0, complete_step(&text, 1, b"null"), Ok(recorded.clone()))
        .await;
    m.appends_nothing(0, fail_step(&text, 1, false), Ok(recorded))
        .await;
    m.verify().await;
}

/// T5: a run timeout that ends a run with a timed step open takes the step's deadline with it,
/// in the model as in the store.
#[tokio::test]
async fn execution_model_run_end_clears_step_deadline() {
    let mut m = Model::new().await;
    m.put(Definition {
        run_timeout_seconds: Some(10),
        step_timeout_seconds: Some(30),
        ..def("ends", "v1", &[])
    })
    .await;
    m.start("ends", b"null", None).await;
    let lease = m.claim(0, &["ends@v1"]).await.unwrap();
    m.open_step(0, &lease, 1, false, b"null").await;
    m.clock.step(10_000);
    m.fire(0, FireLimit::new(1).unwrap()).await;
    m.verify().await;
}

/// RUN-1: request-only Invalid precedes every fence and the execution-over table.
#[tokio::test]
async fn execution_model_zero_failed_step() {
    let seed = setting("RUN_MODEL_SEED").unwrap_or(256);
    let _hint = Replay(seed);
    let mut rng = Seed(seed);
    let mut m = Model::new().await;
    m.put(def("zero", "v1", &[])).await;
    m.start("zero", &rng.bytes(), None).await;
    let owner = usize::try_from(rng.pick(3)).unwrap();
    let foreign = (owner + 1) % 3;
    let pair = ["zero@v1"];
    let stale = m.claim(owner, &pair).await.unwrap();
    m.released(owner, &stale).await;
    let after_release = m.send(owner, fail_from_step(&stale.to_string(), 0)).await;
    m.settle().await;
    let live = m.claim(owner, &pair).await.unwrap();
    let live_text = live.to_string();
    let stale_text = stale.to_string();
    let mut outcomes = vec![("released", after_release)];
    let cases = [
        ("malformed", owner, "malformed"),
        ("unknown run", owner, UNKNOWN_LEASE),
        ("superseded", owner, &stale_text),
        ("foreign key", foreign, &live_text),
        ("running", owner, &live_text),
    ];
    for (label, who, lease) in cases {
        outcomes.push((label, m.send(who, fail_from_step(lease, 0)).await));
        m.settle().await;
    }
    m.finished(owner, &live, &rng.bytes()).await;
    outcomes.push(("ended", m.send(owner, fail_from_step(&live_text, 0)).await));
    m.settle().await;
    m.verify().await;
    for (label, outcome) in &outcomes {
        assert_eq!(
            outcome.as_ref().err().map(Refusal::kind),
            Some(ErrorKind::Invalid),
            "RUN-1 failed_step zero ({label}): {outcomes:?}; replay with RUN_MODEL_SEED={seed}",
        );
    }
}
