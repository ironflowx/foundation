//! Internal and unstable execution-table test helpers for this repository.

mod memory;

pub use memory::{MemoryTables, summary};

use std::fmt::Debug;

use ironflowx_core::{Emitter, IncarnationToken, RunId, Timestamp};

use crate::{
    Definition, ExecutionTables, ExecutionView, Function, JournalBefore, JournalRow, Origin,
    PageBudget, QueuedBecause, Recorded, RetryTarget, Run, RunError, RunFilter, Status, Step,
    StepRef, list_runs,
};

/// Checks the same setters and reads on each implementation. `make` opens empty tables.
pub fn run<T>(make: impl Fn() -> T)
where
    T: ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>,
{
    functions(&mut make());
    run_creation(&mut make());
    leases(&mut make());
    step_outcomes(&mut make());
    missing_steps(&mut make());
    retries(&mut make());
    ended_runs(&mut make());
    start_keys(&mut make());
    forks(&mut make());
    claims(&mut make());
    run_sequence_bounds(&mut make());
    journals(&mut make());
    journal_pages(&mut make());
    runs_by_code(&mut make());
    relabels(&mut make());
    explain_reads(&mut make());
    sleeps(&mut make());
    deadlines(&mut make());
    step_timeouts(&mut make());
    counting_step_deadlines(&mut make());
    execution_ends(&mut make());
}

fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis)
}

fn by(n: u32) -> Emitter {
    format!("key:0190b5f0-0000-7000-8000-{n:012}")
        .parse()
        .unwrap()
}

fn queued(n: u32, due: i64) -> Run {
    Run {
        forked_from: None,
        id: format!("0190b5f0-0000-7000-8000-{n:012}").parse().unwrap(),
        sequence: n.into(),
        function: "charge".into(),
        code: "v1".into(),
        status: Status::Queued,
        origin: Origin::Input(br#"{"amount":  1}"#.to_vec()),
        created_at: at(due - 1),
        created_by: by(1),
        due_at: Some(at(due)),
        execution: 0,
        lease_until: None,
        lease_seconds: 0,
        claimed_by: None,
        lost_leases: 0,
        body_failures: 0,
        retry: None,
        steps: 0,
        step: None,
        output: None,
        error: None,
        ended_at: None,
        relabelled: false,
        deadline: None,
        timed_out: false,
        step_deadline: None,
        journal_length: 0,
    }
}

fn read_run(t: &impl ExecutionView<Error: Debug>, id: RunId) -> Run {
    t.run(id).expect("read run").expect("run exists")
}

fn running(t: &mut impl ExecutionTables<Error: Debug>, n: u32) -> RunId {
    let run = queued(n, 100);
    t.create_run(&run).unwrap();
    t.claim(run.id, 1, at(10_100), 10, &by(2)).unwrap();
    run.id
}

fn step(position: u32) -> Step {
    Step {
        position,
        name: format!("step-{position}"),
        once: true,
        input: Some(b"[ 1 ]".to_vec()),
        execution: 1,
        failures: 0,
        output: None,
        error: None,
        sleep_until: None,
        deadline: None,
    }
}

fn step_error(step: &Step, code: Option<&str>) -> RunError {
    RunError {
        code: code.map(str::to_owned),
        message: "step failed".into(),
        step: Some(StepRef {
            position: step.position,
            name: step.name.clone(),
        }),
    }
}

fn body_error() -> RunError {
    RunError {
        code: Some("body.failure".into()),
        message: "body failed".into(),
        step: None,
    }
}

fn functions(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let mut function = Function {
        definition: Definition {
            name: "charge".into(),
            code: "v1".into(),
            triggers: vec!["order.retried".into(), "order.placed".into()],
            max_attempts: Some(3),
            first_delay_seconds: Some(4),
            max_delay_seconds: Some(60),
            run_timeout_seconds: Some(86_400),
            step_timeout_seconds: None,
        },
        put_at: at(100),
        put_by: by(1),
    };
    t.put_function(&function).unwrap();
    function.definition.triggers.reverse();
    assert_eq!(
        t.function("charge").unwrap(),
        Some(function.clone()),
        "function inserted"
    );
    let mut other = function.clone();
    other.definition.name = "refund".into();
    t.put_function(&other).unwrap();
    assert_eq!(
        t.triggered("order.placed").unwrap(),
        [
            ("charge".into(), "v1".into(), Some(86_400)),
            ("refund".into(), "v1".into(), Some(86_400))
        ],
        "triggered functions read in name order"
    );

    let mut duplicate = function.clone();
    duplicate.definition.triggers.push("order.placed".into());
    assert!(
        t.put_function(&duplicate).is_err(),
        "duplicate triggers refuse the put"
    );
    assert_eq!(
        t.function("charge").unwrap(),
        Some(function.clone()),
        "failed put preserves its function"
    );

    function.definition.code = "v2".into();
    function.definition.triggers = vec!["order.refunded".into()];
    function.definition.max_attempts = None;
    function.put_at = at(200);
    function.put_by = by(2);
    t.put_function(&function).unwrap();
    assert_eq!(
        t.function("charge").unwrap(),
        Some(function),
        "function replaced"
    );
    assert_eq!(
        t.function("refund").unwrap(),
        Some(other),
        "other function kept"
    );
    assert_eq!(
        t.triggered("order.placed").unwrap(),
        [("refund".into(), "v1".into(), Some(86_400))],
        "old triggers removed only for the replaced function"
    );
    assert_eq!(
        t.triggered("order.refunded").unwrap(),
        [("charge".into(), "v2".into(), Some(86_400))],
        "replacement trigger installed"
    );
}

fn run_creation(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let run = queued(1, 100);
    t.create_run(&run).unwrap();
    assert_eq!(read_run(t, run.id), run, "run created");
    let duplicate_id = Run {
        sequence: 2,
        ..run.clone()
    };
    let duplicate_sequence = Run {
        sequence: 1,
        ..queued(2, 200)
    };
    assert!(
        t.create_run(&duplicate_id).is_err(),
        "cannot reuse a run ID"
    );
    assert!(
        t.create_run(&duplicate_sequence).is_err(),
        "cannot reuse a run sequence"
    );
    assert_eq!(
        read_run(t, run.id),
        run,
        "duplicate run refusals preserve the original"
    );
    assert_eq!(
        t.run(duplicate_sequence.id).unwrap(),
        None,
        "duplicate sequence did not create a run"
    );
}

fn leases(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let mut run = queued(1, 100);
    t.create_run(&run).unwrap();
    let other = running(t, 2);
    let other_run = read_run(t, other);
    let id = run.id;

    t.claim(id, 1, at(10_100), 10, &by(2))
        .expect("claim touches its own run");
    run.status = Status::Running;
    run.execution = 1;
    run.lease_until = Some(at(10_100));
    run.lease_seconds = 10;
    run.claimed_by = Some(by(2));
    run.due_at = None;
    assert_eq!(read_run(t, id), run, "claim installed lease");

    t.renew(id, at(10_500)).expect("renew touches its own run");
    run.lease_until = Some(at(10_500));
    assert_eq!(read_run(t, id), run, "lease renewed");

    t.lose_lease(id, 3).unwrap();
    run.lost_leases = 3;
    assert_eq!(read_run(t, id), run, "consecutive lost leases set");

    t.claim(id, 2, at(20_500), 10, &by(3))
        .expect("a lapsed running run may be claimed");
    run.execution = 2;
    run.lease_until = Some(at(20_500));
    run.claimed_by = Some(by(3));
    assert_eq!(
        read_run(t, id),
        run,
        "reclaim replaces the lease and keeps lost leases"
    );

    t.release(id, at(10_600)).unwrap();
    run.status = Status::Queued;
    run.due_at = Some(at(10_600));
    run.lease_until = None;
    assert_eq!(
        read_run(t, id),
        run,
        "release clears the lease and requeues"
    );
    assert_eq!(
        read_run(t, other),
        other_run,
        "other run untouched by lease changes"
    );

    assert!(
        t.renew(id, at(10_600)).is_err(),
        "cannot renew a queued run"
    );
    assert!(
        t.lose_lease(id, 4).is_err(),
        "cannot lose a queued run's lease"
    );
    assert!(
        t.release(id, at(800)).is_err(),
        "cannot release a queued run"
    );
    assert_eq!(
        read_run(t, id),
        run,
        "refused lease changes leave the run alone"
    );

    let missing = queued(3, 300).id;
    assert!(
        t.claim(missing, 1, at(10_500), 10, &by(2)).is_err(),
        "cannot claim a missing run"
    );
    assert_eq!(
        t.run(missing).unwrap(),
        None,
        "refused claim did not create a run"
    );
}

fn step_outcomes(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let id = running(t, 1);
    let other = running(t, 2);
    let first = step(1);
    let next = step(2);
    t.begin_step(other, &first).unwrap();
    let mut run = read_run(t, id);

    let proposed = Step {
        failures: 2,
        output: Some(b"0".to_vec()),
        error: Some(step_error(&first, None)),
        // Only a sleep's companion sets it.
        sleep_until: Some(at(5)),
        deadline: None,
        ..first.clone()
    };
    t.begin_step(id, &proposed).unwrap();
    run.steps = 1;
    run.step = Some(first.name.clone());
    assert_eq!(
        t.step(id, 1).unwrap(),
        first,
        "first begin records the step"
    );
    assert_eq!(
        read_run(t, id),
        run,
        "first begin records the open step on the run"
    );

    t.release(id, at(200)).unwrap();
    t.claim(id, 2, at(10_200), 10, &by(3)).unwrap();
    let begun_again = Step {
        once: false,
        input: Some(b"99".to_vec()),
        execution: 2,
        ..first.clone()
    };
    t.begin_step(id, &begun_again).unwrap();
    let mut first = Step {
        execution: 2,
        ..first
    };
    assert_eq!(
        t.step(id, 1).unwrap(),
        first,
        "begin again keeps the first begin's input and once"
    );
    let mut run = read_run(t, id);
    let renamed = Step {
        name: "new-name".into(),
        ..begun_again
    };
    assert!(
        t.begin_step(id, &renamed).is_err(),
        "an open step cannot be renamed"
    );
    assert_eq!(read_run(t, id), run, "rename leaves the run alone");
    assert_eq!(
        t.step(id, 1).unwrap(),
        first,
        "rename leaves the step alone"
    );

    t.lose_lease(id, 4).unwrap();
    t.complete_step(id, 1, b"[ 2 ]").unwrap();
    first.output = Some(b"[ 2 ]".to_vec());
    run.step = None;
    run.lost_leases = 0;
    assert_eq!(
        t.step(id, 1).unwrap(),
        first,
        "step completion stores the output"
    );
    assert_eq!(
        read_run(t, id),
        run,
        "step completion clears the open step and lost leases"
    );

    t.begin_step(id, &next).unwrap();
    t.lose_lease(id, 3).unwrap();
    // Names step 1, not the failed step: a store keeps the reference it is told (D137).
    let error = step_error(&first, Some("ironflowx.unknown_outcome"));
    t.fail_step(id, 2, &error, true).unwrap();
    let failed = Step {
        failures: 1,
        error: Some(error.clone()),
        ..next
    };
    run.steps = 2;
    run.error = Some(error);
    assert_eq!(
        t.step(id, 2).unwrap(),
        failed,
        "step failure counts when requested even for an engine code"
    );
    assert_eq!(
        read_run(t, id),
        run,
        "step failure clears the open step and lost leases"
    );
    assert_eq!(
        t.step(other, 1).unwrap(),
        step(1),
        "outcome only changes its own run's step"
    );

    let uncounted_step = step(3);
    let uncounted_error = step_error(&uncounted_step, None);
    t.begin_step(id, &uncounted_step).unwrap();
    t.fail_step(id, 3, &uncounted_error, false).unwrap();
    let uncounted_failure = Step {
        error: Some(uncounted_error),
        ..uncounted_step
    };
    assert_eq!(
        t.step(id, 3).unwrap(),
        uncounted_failure,
        "step failure adds nothing when counts is false"
    );

    // Keep a different step open so a refused outcome cannot silently clear the run's open step.
    t.begin_step(id, &step(4)).unwrap();
    let before = read_run(t, id);
    for resolved in [first, failed, uncounted_failure] {
        let position = resolved.position;
        let error = step_error(&resolved, Some("other.error"));
        let again = Step {
            execution: 3,
            ..resolved.clone()
        };
        assert!(
            t.begin_step(id, &again).is_err(),
            "cannot re-begin resolved step {position}"
        );
        assert!(
            t.complete_step(id, position, b"3").is_err(),
            "cannot complete resolved step {position}"
        );
        assert!(
            t.fail_step(id, position, &error, true).is_err(),
            "cannot fail resolved step {position}"
        );
        assert!(
            t.retry(id, &error, at(800), RetryTarget::Step(position))
                .is_err(),
            "cannot retry resolved step {position}"
        );
        assert_eq!(
            t.step(id, position).unwrap(),
            resolved,
            "refusal preserves step {position}"
        );
        assert_eq!(
            read_run(t, id),
            before,
            "resolved step refusal leaves the run alone"
        );
    }
}

fn missing_steps(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let id = running(t, 1);
    let missing_run = queued(2, 200).id;
    let step = step(1);
    let error = step_error(&step, None);
    let run = read_run(t, id);
    assert!(
        t.begin_step(missing_run, &step).is_err(),
        "cannot begin a step without its run"
    );
    assert!(
        t.step(missing_run, 1).is_err(),
        "refused begin leaves no orphan step"
    );
    assert!(
        t.complete_step(id, 1, b"1").is_err(),
        "cannot complete a missing step"
    );
    assert!(
        t.fail_step(id, 1, &error, true).is_err(),
        "cannot fail a missing step"
    );
    assert!(
        t.retry(id, &error, at(400), RetryTarget::Step(1)).is_err(),
        "cannot retry a missing step"
    );
    assert_eq!(
        read_run(t, id),
        run,
        "missing step refusals leave the run alone"
    );

    // A run counting steps 1 and 2 whose rows are gone; another run has step 1.
    let counted = Run {
        steps: 2,
        ..queued(3, 300)
    };
    t.create_run(&counted).unwrap();
    t.claim(counted.id, 1, at(10_300), 10, &by(2)).unwrap();
    t.begin_step(id, &step).unwrap();
    t.begin_step(counted.id, &self::step(3)).unwrap();
    let run = read_run(t, counted.id);
    assert_eq!((run.steps, run.step.as_deref()), (3, Some("step-3")));
    for position in [1, 2] {
        assert!(
            t.begin_step(counted.id, &self::step(position)).is_err(),
            "begin recreated counted step {position}, beside another run's or a later row"
        );
        assert!(t.step(counted.id, position).is_err());
    }
    assert_eq!(
        read_run(t, counted.id),
        run,
        "refused begins of counted steps leave the run alone"
    );
}

fn retries(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let id = running(t, 1);
    let other = running(t, 2);
    t.begin_step(id, &step(1)).unwrap();
    t.complete_step(id, 1, b"1").unwrap();
    let open = step(2);
    let target = RetryTarget::Step(2);
    t.begin_step(id, &open).unwrap();
    t.begin_step(other, &open).unwrap();
    t.lose_lease(id, 3).unwrap();
    let mut run = read_run(t, id);
    let other_run = read_run(t, other);
    // Error metadata describes the failure and cannot select the counter or retry target.
    let error = body_error();
    t.retry(id, &error, at(500), target).unwrap();
    run.status = Status::Queued;
    run.lease_until = None;
    run.due_at = Some(at(500));
    run.error = Some(error.clone());
    run.lost_leases = 0;
    run.retry = Some(target);
    let retried = Step {
        failures: 1,
        ..open.clone()
    };
    assert_eq!(
        t.step(id, 2).unwrap(),
        retried,
        "step retry counts but leaves the step open"
    );
    assert_eq!(
        read_run(t, id),
        run,
        "step retry queues with its target and resets lost leases"
    );
    assert!(
        t.retry(id, &error, at(600), target).is_err(),
        "cannot retry a queued run's step"
    );
    assert_eq!(
        t.step(id, 2).unwrap(),
        retried,
        "refused retry leaves its step alone"
    );

    let error = step_error(&open, Some("try.again"));
    assert!(
        t.retry(id, &error, at(700), RetryTarget::Body).is_err(),
        "cannot retry a queued run's body"
    );
    assert_eq!(read_run(t, id), run, "refused retries leave the run alone");

    t.claim(id, 2, at(20_500), 20, &by(3)).unwrap();
    run.status = Status::Running;
    run.execution = 2;
    run.lease_until = Some(at(20_500));
    run.lease_seconds = 20;
    run.claimed_by = Some(by(3));
    run.due_at = None;
    run.retry = None;
    assert_eq!(read_run(t, id), run, "claim clears the retry target");

    let begun_again = Step {
        execution: 2,
        ..open.clone()
    };
    t.begin_step(id, &begun_again).unwrap();
    let retried = Step {
        execution: 2,
        ..retried
    };
    assert_eq!(
        t.step(id, 2).unwrap(),
        retried,
        "begin again keeps the failure count"
    );
    t.lose_lease(id, 2).unwrap();
    let mut run = read_run(t, id);
    t.retry(id, &error, at(900), RetryTarget::Body).unwrap();
    run.status = Status::Queued;
    run.due_at = Some(at(900));
    run.lease_until = None;
    run.error = Some(error);
    run.retry = Some(RetryTarget::Body);
    run.lost_leases = 0;
    run.body_failures = 1;
    assert_eq!(
        read_run(t, id),
        run,
        "body retry counts just the body failure"
    );
    assert_eq!(
        t.step(id, 2).unwrap(),
        retried,
        "body retry leaves steps alone"
    );

    t.claim(id, 3, at(20_900), 20, &by(3)).unwrap();
    let final_error = step_error(&retried, Some("worker.error"));
    t.fail_step(id, 2, &final_error, true).unwrap();
    let retried = Step {
        failures: 2,
        error: Some(final_error),
        ..retried
    };
    assert_eq!(
        t.step(id, 2).unwrap(),
        retried,
        "worker-coded failure adds to the retry count"
    );

    assert_eq!(
        read_run(t, other),
        other_run,
        "other run untouched by retries"
    );
    assert_eq!(
        t.step(other, 2).unwrap(),
        open,
        "other run's step untouched by retries"
    );
}

fn ended_runs(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let failed = running(t, 1);
    let completed = running(t, 2);
    let mut run = read_run(t, failed);
    t.lose_lease(failed, 3).unwrap();
    t.terminal_failure_reported(failed, false).unwrap();
    assert_eq!(
        read_run(t, failed),
        run,
        "terminal step report resets lost leases"
    );

    t.lose_lease(failed, 2).unwrap();
    t.terminal_failure_reported(failed, true).unwrap();
    run.body_failures = 1;
    assert_eq!(
        read_run(t, failed),
        run,
        "terminal body report also counts a failure"
    );

    let error = step_error(&step(1), Some("engine.failure"));
    t.fail_run(failed, &error, at(300)).unwrap();
    run.status = Status::Failed;
    run.error = Some(error);
    run.ended_at = Some(at(300));
    run.lease_until = None;
    assert_eq!(
        read_run(t, failed),
        run,
        "failure ends the run and clears the lease"
    );
    assert!(
        t.terminal_failure_reported(failed, true).is_err(),
        "cannot report on an ended run"
    );
    assert_eq!(
        read_run(t, failed),
        run,
        "refused report leaves the run alone"
    );

    let failed_run = run;

    let mut run = read_run(t, completed);
    t.complete_run(completed, b"[ 3 ]", at(350)).unwrap();
    run.status = Status::Completed;
    run.output = Some(b"[ 3 ]".to_vec());
    run.ended_at = Some(at(350));
    run.lease_until = None;
    assert_eq!(
        read_run(t, completed),
        run,
        "completion ends the run and clears the lease"
    );
    assert!(
        t.fail_run(completed, &body_error(), at(400)).is_err(),
        "cannot fail a completed run"
    );
    for (id, expected) in [(failed, failed_run), (completed, run)] {
        let status = expected.status.as_str();
        assert!(
            t.renew(id, at(10_600)).is_err(),
            "cannot renew a {status} run"
        );
        assert!(
            t.lose_lease(id, 4).is_err(),
            "cannot lose a {status} run's lease"
        );
        assert!(
            t.release(id, at(400)).is_err(),
            "cannot release a {status} run"
        );
        assert_eq!(
            read_run(t, id),
            expected,
            "refused writes leave the {status} run alone"
        );
    }
}

fn start_keys(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let run = queued(1, 100);
    let mut other = queued(2, 200);
    other.function = "refund".into();
    t.create_run(&run).unwrap();
    t.create_run(&other).unwrap();
    assert_eq!(t.started("start").unwrap(), None, "missing start key");
    t.start_key("start", run.id).unwrap();
    t.start_key("other", other.id).unwrap();
    assert!(
        t.start_key("start", other.id).is_err(),
        "a start key can be taken only once"
    );
    assert_eq!(
        t.started("start").unwrap(),
        Some((run.id, run.function)),
        "start key preserves its run and function"
    );
    assert_eq!(
        t.started("other").unwrap(),
        Some((other.id, other.function)),
        "other start key"
    );
    // A key can outlive its run in a damaged store; reads report the missing run as an error.
    t.start_key("dangling", queued(3, 300).id).unwrap();
    assert!(
        t.started("dangling").is_err(),
        "start key whose run is missing"
    );
}

fn claims(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let mut runs = [
        queued(1, 100),
        queued(2, 100),
        queued(3, 200),
        queued(4, 50),
        queued(5, 50),
        queued(6, 50),
        queued(7, 50),
        queued(8, 50),
        queued(9, 50),
        queued(10, 50),
        queued(11, 50),
        queued(12, 50),
        queued(13, 50),
        queued(14, 50),
    ];
    // The effective due times of these runs are in the reverse order of their deadlines.
    // A stale due time exercises that a running run uses its lease alone.
    for (index, deadline, length) in [
        (3, 10_100, 20),
        (4, 10_200, 10),
        (9, 10_100, 20),
        (10, 10_300, 20),
        (11, 10_200, 10),
    ] {
        runs[index].status = Status::Running;
        runs[index].lease_until = Some(at(deadline));
        runs[index].lease_seconds = length;
    }
    // Ended rows have neither due time in use. Give them both to probe the status predicates.
    runs[5].status = Status::Completed;
    runs[5].lease_until = Some(at(70));
    runs[6].status = Status::Failed;
    runs[6].lease_until = Some(at(80));
    runs[7].code = "v2".into();
    runs[8].function = "refund".into();
    runs[9].code = "near".into();
    runs[10].code = "near".into();
    runs[11].code = "near".into();
    // These ended runs have deadlines in the indexed lease range for the open below.
    for (index, status, deadline) in [
        (12, Status::Completed, 10_100),
        (13, Status::Failed, 10_200),
    ] {
        runs[index].status = status;
        runs[index].code = "ended".into();
        runs[index].lease_until = Some(at(deadline));
    }
    for run in &runs {
        t.create_run(run).unwrap();
    }

    let charge = ("charge".into(), "v1".into());
    let refund = ("refund".into(), "v1".into());
    let check = |pairs: &[_], now, opened, want: &[usize], case| {
        for (skip, expected) in want
            .iter()
            .map(|i| Some(&runs[*i - 1]))
            .chain([None])
            .enumerate()
        {
            let actual = t
                .claimable(pairs, at(now), at(opened), u32::try_from(skip).unwrap())
                .unwrap();
            assert_eq!(actual.as_ref(), expected, "{case}, skip {skip}");
        }
    };
    check(&[], 100, 0, &[], "no claim pairs");
    // decide refuses duplicate pairs. A direct call still follows the SQL adapter's cursor.
    check(
        &[charge.clone(), charge.clone()],
        100,
        0,
        &[1, 1, 2, 2],
        "repeated pairs follow the SQL cursor",
    );
    check(
        std::slice::from_ref(&charge),
        99,
        0,
        &[],
        "no early queued or running claim",
    );
    check(
        &[charge.clone(), refund],
        100,
        0,
        &[9, 1, 2],
        "claim pair, queue boundary and sequence order",
    );
    check(
        std::slice::from_ref(&charge),
        200,
        0,
        &[1, 2, 3],
        "third queued run due",
    );
    check(
        std::slice::from_ref(&charge),
        10_200,
        -20_000,
        &[1, 2, 3, 4, 5],
        "lease deadline decides",
    );
    check(
        std::slice::from_ref(&charge),
        10_199,
        200,
        &[1, 2, 3],
        "later open protects both leases",
    );
    check(
        std::slice::from_ref(&charge),
        10_200,
        200,
        &[1, 2, 3, 5],
        "short open protection reached",
    );
    check(
        std::slice::from_ref(&charge),
        20_199,
        200,
        &[1, 2, 3, 5],
        "long open protection still in effect",
    );
    check(
        std::slice::from_ref(&charge),
        20_200,
        200,
        &[1, 2, 3, 5, 4],
        "open protection orders lapsed claims",
    );

    // The first result must win within the running branch even when its LIMIT is one.
    let near = [("charge".into(), "near".into())];
    check(
        &near,
        20_200,
        200,
        &[12, 10, 11],
        "first claim within the protected branch",
    );

    // The same lease at and one millisecond below the cutoff appears once in either range.
    let longest_lease = i64::from(crate::MAX_LEASE_SECONDS) * 1_000;
    check(
        &[("charge".into(), "ended".into())],
        10_200,
        10_100 - longest_lease,
        &[],
        "ended runs are excluded from the indexed claim range",
    );
    check(
        &near,
        10_300,
        10_100 - longest_lease,
        &[10, 12, 11],
        "order within the indexed lease branch",
    );
    for opened in [10_100 - longest_lease, 10_101 - longest_lease] {
        check(
            std::slice::from_ref(&charge),
            10_100,
            opened,
            &[1, 2, 3, 4],
            "claim at the query cutoff",
        );
        check(
            std::slice::from_ref(&charge),
            10_099,
            opened,
            &[1, 2, 3],
            "lease one millisecond early",
        );
    }
    check(
        std::slice::from_ref(&charge),
        i64::MAX - 1,
        i64::MAX - 1,
        &[1, 2, 3],
        "saturating open protection before the limit",
    );
    check(
        &[charge],
        i64::MAX,
        i64::MAX - 1,
        &[1, 2, 3, 4, 5],
        "saturating open protection at the limit",
    );
}

fn run_sequence_bounds(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let first = queued(1, 100);
    let last = Run {
        sequence: i64::MAX.unsigned_abs(),
        ..queued(2, 200)
    };
    t.create_run(&first).unwrap();
    t.create_run(&last).unwrap();

    let token: IncarnationToken = "00000000000000000000000000000001".parse().unwrap();
    for (before, expected) in [
        (None, vec![last.id, first.id]),
        (Some(u64::MAX), vec![last.id, first.id]),
        (Some(last.sequence), vec![first.id]),
    ] {
        let cursor = before.map(|sequence| format!("{token}.{sequence}"));
        let page = list_runs(t, token, &RunFilter::default(), None, cursor.as_deref()).unwrap();
        let ids: Vec<_> = page.runs.into_iter().map(|run| run.id).collect();
        assert_eq!(ids, expected, "run listing with cursor {cursor:?}");
    }
}

/// A list by code label holds the runs on that label, alone and beside each other filter, newest
/// first and below a cursor's sequence.
fn runs_by_code(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let event: ironflowx_core::EventId = "0190b5f0-0000-7000-8000-000000000099".parse().unwrap();
    let on = |n: u32, function: &str, code: &str| Run {
        function: function.into(),
        code: code.into(),
        ..queued(n, 100)
    };
    t.create_run(&on(1, "charge", "v1")).unwrap();
    t.create_run(&Run {
        origin: Origin::Event(event),
        ..on(2, "charge", "v1")
    })
    .unwrap();
    t.create_run(&on(3, "refund", "v1")).unwrap();
    t.create_run(&on(4, "charge", "v2")).unwrap();
    let running = on(5, "charge", "v1");
    t.create_run(&running).unwrap();
    t.claim(running.id, 1, at(10_100), 10, &by(2)).unwrap();
    let queued = Some(Status::Queued);
    for (function, code, status, event, before, expected) in [
        (None, "v1", None, None, None, vec![5, 3, 2, 1]),
        (None, "v2", None, None, None, vec![4]),
        (None, "v3", None, None, None, vec![]),
        (Some("charge"), "v1", None, None, None, vec![5, 2, 1]),
        (Some("refund"), "v2", None, None, None, vec![]),
        (None, "v1", queued, None, None, vec![3, 2, 1]),
        (Some("charge"), "v1", queued, None, None, vec![2, 1]),
        (None, "v1", None, Some(event), None, vec![2]),
        (None, "v2", None, Some(event), None, vec![]),
        (None, "v1", None, None, Some(3), vec![2, 1]),
    ] {
        let runs = t
            .runs_before(function, Some(code), status, event, before, 20)
            .unwrap();
        let sequences: Vec<u64> = runs.iter().map(|r| r.sequence).collect();
        assert_eq!(
            sequences, expected,
            "{function:?} {code} {status:?} {event:?} {before:?}"
        );
    }
}

#[cfg(test)]
#[test]
fn memory_tables_follow_the_contract() {
    run(MemoryTables::default);
}

/// The rows `journal_rows` reads with a fresh budget of `limit`, and whether it refused one.
fn read_rows(
    t: &impl ExecutionView<Error: Debug>,
    run: RunId,
    position: Option<u32>,
    after: u32,
    limit: u32,
) -> (Vec<JournalRow>, bool) {
    let mut budget = PageBudget::new(std::num::NonZeroU32::new(limit));
    let rows = t.journal_rows(run, position, after, &mut budget).unwrap();
    (rows, budget.refused())
}

/// Every kind of journal entry is stored as told, each run numbered on its own from 1, and read
/// back in number order from past a number, up to a limit; with a position, that step's and every
/// claim. What the rows up to a number say: the latest claim, the body failures, and each asked
/// step's failures by code.
fn journals(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let id = queued(1, 100).id;
    let other = queued(2, 100).id;
    t.create_run(&queued(1, 100)).unwrap();
    t.create_run(&queued(2, 100)).unwrap();
    let first = step(1);
    let kinds = [
        Recorded::Created {
            function: "charge".into(),
            code: "v1".into(),
        },
        Recorded::Claimed {
            execution: 1,
            lease_until: at(10_100),
            lost_leases: None,
        },
        Recorded::Claimed {
            execution: 2,
            lease_until: at(20_100),
            lost_leases: Some(3),
        },
        Recorded::Released,
        Recorded::StepBegan {
            position: 1,
            deadline: None,
        },
        Recorded::StepCompleted { position: 1 },
        Recorded::StepFailed {
            position: 2,
            error: step_error(&first, Some("declined")),
            due_at: Some(at(30_000)),
        },
        Recorded::StepFailed {
            position: 2,
            error: step_error(&first, None),
            due_at: None,
        },
        Recorded::BodyFailed {
            error: body_error(),
            due_at: at(40_000),
        },
        Recorded::Completed,
        Recorded::Failed {
            error: body_error(),
            lost_leases: Some(10),
        },
        Recorded::Failed {
            error: step_error(&first, Some("declined")),
            lost_leases: None,
        },
    ];
    let mut want = Vec::new();
    for (i, kind) in kinds.iter().enumerate() {
        let n = u32::try_from(i).unwrap() + 1;
        t.journal(id, at(i64::from(n) * 1_000), &by(n), kind)
            .unwrap();
        want.push(JournalRow {
            number: n,
            at: at(i64::from(n) * 1_000),
            by: by(n),
            recorded: kind.clone(),
        });
        if n == 2 {
            // Another run's entries take none of this run's numbers.
            t.journal(other, at(5), &by(9), &kinds[0]).unwrap();
        }
    }
    assert_eq!(
        read_rows(t, id, None, 0, 200),
        (want.clone(), false),
        "every entry, in order"
    );
    assert_eq!(
        read_rows(t, id, None, 3, 2),
        (want[3..5].to_vec(), true),
        "after a number, up to a limit"
    );
    assert_eq!(
        read_rows(t, id, None, 10, 2),
        (want[10..].to_vec(), false),
        "the last rows, the limit not reached"
    );
    assert_eq!(
        read_rows(t, other, None, 0, 200),
        (
            vec![JournalRow {
                number: 1,
                at: at(5),
                by: by(9),
                recorded: kinds[0].clone(),
            }],
            false
        ),
        "each run numbered from 1"
    );
    assert_eq!(
        read_rows(t, queued(3, 100).id, None, 0, 200),
        (vec![], false),
        "a run with no entry has an empty journal"
    );
    // Entries whose run is gone are a store that lost its row; past them, nothing is read.
    let lost = queued(4, 100).id;
    t.journal(lost, at(1), &by(1), &kinds[0]).unwrap();
    assert!(
        t.journal_rows(lost, None, 0, &mut PageBudget::new(None))
            .is_err(),
        "entries without their run"
    );
    assert_eq!(
        read_rows(t, lost, None, 1, 200),
        (vec![], false),
        "none past them"
    );
    let numbers = |(rows, refused): (Vec<JournalRow>, bool)| {
        (rows.iter().map(|r| r.number).collect::<Vec<_>>(), refused)
    };
    assert_eq!(
        numbers(read_rows(t, id, Some(2), 0, 200)),
        (vec![3, 7, 8], false),
        "step 2's rows, after the latest claim before them, which asks nothing of the limit"
    );
    assert_eq!(
        numbers(read_rows(t, id, Some(2), 0, 1)),
        (vec![3, 7], true),
        "a limit of 1 by position: the claim, then one row of the step"
    );
    assert_eq!(
        numbers(read_rows(t, id, Some(1), 5, 200)),
        (vec![6], false),
        "by position, after a number"
    );
    assert_eq!(
        numbers(read_rows(t, id, Some(9), 0, 200)),
        (vec![], false),
        "a position never reached: no row of it, nor a claim"
    );
    assert_eq!(
        t.journal_before(id, 8, &[2, 1]).unwrap(),
        JournalBefore {
            execution: 2,
            body_failures: 0,
            step_failures: vec![(2, None, 1), (2, Some("declined".into()), 1)],
        },
        "through the step's two failures"
    );
    assert_eq!(
        t.journal_before(id, 9, &[]).unwrap(),
        JournalBefore {
            execution: 2,
            body_failures: 1,
            step_failures: vec![],
        },
        "through the body failure, asking of no step"
    );
    assert_eq!(
        t.journal_before(id, 2, &[2]).unwrap(),
        JournalBefore {
            execution: 1,
            body_failures: 0,
            step_failures: vec![],
        },
        "through the first claim"
    );
    assert_eq!(
        t.journal_before(id, 0, &[2]).unwrap(),
        JournalBefore::default(),
        "before every row"
    );
}

/// A page stops before its rows' payloads pass 3 MiB, with at least one row: the bytes of a
/// run's input and output, a step's input and output, and an error's code and message, as
/// `JournalEntry::payload_bytes` counts them. Exactly 3 MiB fits.
fn journal_pages(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    const MIB: usize = 1024 * 1024;
    // 1 `created`, with its run's 14 bytes of input, and 2 `claimed`; then per step, its begin,
    // with no input, and its completion with an output of the bytes given; then a failure of a
    // further step, whose begin is not noted: 4 bytes of error in 2 characters.
    fn journal_with(
        t: &mut impl ExecutionTables<Error: Debug>,
        n: u32,
        outputs: &[usize],
    ) -> RunId {
        let run = queued(n, 100);
        let id = run.id;
        t.create_run(&run).unwrap();
        let created = Recorded::Created {
            function: "charge".into(),
            code: "v1".into(),
        };
        t.journal(id, at(1), &by(1), &created).unwrap();
        t.claim(id, 1, at(10_100), 10, &by(2)).unwrap();
        let claimed = Recorded::Claimed {
            execution: 1,
            lease_until: at(10_100),
            lost_leases: None,
        };
        t.journal(id, at(2), &by(2), &claimed).unwrap();
        let mut position = 0;
        for &bytes in outputs {
            position += 1;
            let begun = Step {
                input: None,
                ..step(position)
            };
            t.begin_step(id, &begun).unwrap();
            let began = Recorded::StepBegan {
                position,
                deadline: None,
            };
            t.journal(id, at(3), &by(2), &began).unwrap();
            t.complete_step(id, position, &vec![b'1'; bytes]).unwrap();
            let completed = Recorded::StepCompleted { position };
            t.journal(id, at(4), &by(2), &completed).unwrap();
        }
        position += 1;
        let error = RunError {
            code: Some("é".into()),
            message: "ü".into(),
            step: None,
        };
        t.begin_step(id, &step(position)).unwrap();
        t.fail_step(id, position, &error, true).unwrap();
        let failed = Recorded::StepFailed {
            position,
            error,
            due_at: None,
        };
        t.journal(id, at(5), &by(2), &failed).unwrap();
        id
    }
    let numbers = |(rows, refused): (Vec<JournalRow>, bool)| {
        (rows.iter().map(|r| r.number).collect::<Vec<_>>(), refused)
    };
    let input = 14;
    let exact = journal_with(t, 1, &[MIB - input, MIB, MIB - 4]);
    assert_eq!(
        numbers(read_rows(t, exact, None, 0, 200)),
        ((1..=9).collect(), false),
        "exactly 3 MiB, the error's 4 bytes the last"
    );
    let over = journal_with(t, 2, &[MIB - input, MIB, MIB - 3]);
    assert_eq!(
        numbers(read_rows(t, over, None, 0, 200)),
        ((1..=8).collect(), true),
        "a byte over 3 MiB, by the error's bytes, not its characters"
    );
    assert_eq!(
        numbers(read_rows(t, over, None, 8, 200)),
        (vec![9], false),
        "the next page holds the failure"
    );
    let output = journal_with(t, 3, &[MIB - input, MIB, MIB + 1]);
    assert_eq!(
        numbers(read_rows(t, output, None, 0, 200)),
        ((1..=7).collect(), true),
        "a byte over 3 MiB, by an output"
    );
    let alone = journal_with(t, 4, &[3 * MIB + 1]);
    assert_eq!(
        numbers(read_rows(t, alone, None, 0, 200)),
        ((1..=3).collect(), true),
        "an entry over 3 MiB does not join a page"
    );
    assert_eq!(
        numbers(read_rows(t, alone, None, 3, 200)),
        (vec![4], true),
        "an entry over 3 MiB, alone on its page"
    );
    assert_eq!(
        numbers(read_rows(t, alone, Some(1), 0, 200)),
        (vec![2, 3], true),
        "by position: the begin, then not the completion over 3 MiB"
    );
    assert_eq!(
        numbers(read_rows(t, alone, Some(1), 3, 200)),
        (vec![4], false),
        "by position: the completion over 3 MiB, alone"
    );
    // A fork's `forked` counts its run's input, a `carried` its step's input, output and
    // error; neither `forked` entry, which store the fork's step, is that step's.
    let source = running(t, 11);
    // Its 5 bytes of input count too.
    t.begin_step(source, &step(1)).unwrap();
    t.complete_step(source, 1, &vec![b'1'; 3 * MIB - input - 5 - 3])
        .unwrap();
    t.begin_step(
        source,
        &Step {
            input: None,
            ..step(2)
        },
    )
    .unwrap();
    let error = RunError {
        code: Some("é".into()),
        message: "ü".into(),
        step: None,
    };
    t.fail_step(source, 2, &error, true).unwrap();
    let origin = crate::ForkSource {
        run_id: source,
        step: 3,
    };
    let fork = crate::RunForked {
        run: queued(12, 20).id,
        sequence: 12,
        function: "charge".into(),
        code: "v2".into(),
        source: origin,
        origins: vec![crate::OriginRange {
            through: 2,
            origin: source,
        }],
    };
    t.create_fork(&fork, at(20), &by(3)).unwrap();
    let to = Recorded::ForkTo {
        run: fork.run,
        step: 3,
    };
    t.journal(source, at(20), &by(3), &to).unwrap();
    let from = Recorded::ForkFrom {
        code: "v2".into(),
        source: origin,
    };
    t.journal(fork.run, at(20), &by(3), &from).unwrap();
    for position in [1, 2] {
        t.carry_step(fork.run, position, source).unwrap();
        let carried = Recorded::Carried {
            position,
            origin: source,
        };
        t.journal(fork.run, at(20), &by(3), &carried).unwrap();
    }
    t.claim(fork.run, 1, at(10_100), 10, &by(2)).unwrap();
    let claimed = Recorded::Claimed {
        execution: 1,
        lease_until: at(10_100),
        lost_leases: None,
    };
    t.journal(fork.run, at(21), &by(2), &claimed).unwrap();
    t.begin_step(
        fork.run,
        &Step {
            input: None,
            ..step(3)
        },
    )
    .unwrap();
    t.journal(
        fork.run,
        at(22),
        &by(2),
        &Recorded::StepBegan {
            position: 3,
            deadline: None,
        },
    )
    .unwrap();
    t.complete_step(fork.run, 3, b"1").unwrap();
    let completed = Recorded::StepCompleted { position: 3 };
    t.journal(fork.run, at(23), &by(2), &completed).unwrap();
    assert_eq!(
        numbers(read_rows(t, fork.run, None, 0, 200)),
        (vec![1, 2], true),
        "a byte over 3 MiB, by the carried failure's error"
    );
    assert_eq!(
        numbers(read_rows(t, fork.run, None, 2, 200)),
        (vec![3, 4, 5, 6], false),
        "the rest of the fork's journal"
    );
    for (position, rows) in [(1, vec![2]), (2, vec![3]), (3, vec![4, 5, 6])] {
        assert_eq!(
            numbers(read_rows(t, fork.run, Some(position), 0, 200)),
            (rows, false),
            "the fork's step {position}, after the latest claim before its rows"
        );
    }
    assert_eq!(
        numbers(read_rows(t, fork.run, Some(3), 0, 1)),
        (vec![4, 5], true),
        "a claim read for a position takes none of the limit"
    );
    assert_eq!(
        numbers(read_rows(t, source, Some(3), 0, 200)),
        (vec![], false),
        "the source's `forked` is no step of its own"
    );
}

fn forks(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let source = running(t, 1);
    t.begin_step(source, &step(1)).unwrap();
    assert_eq!(t.recorded_origin(source, 1).unwrap(), None);
    t.complete_step(source, 1, b"[ 42 ]").unwrap();
    let other = running(t, 3);
    t.begin_step(other, &step(1)).unwrap();
    assert_eq!(t.recorded_origin(other, 1).unwrap(), None);
    assert_eq!(t.recorded_origin(source, 1).unwrap(), Some(source));
    t.retry(source, &body_error(), at(12), RetryTarget::Body)
        .unwrap();
    t.claim(source, 2, at(13), 10, &by(2)).unwrap();
    t.lose_lease(source, 1).unwrap();
    let counts = read_run(t, source);
    assert_eq!((counts.body_failures, counts.lost_leases), (1, 1));
    let before = read_run(t, source);
    let origin = crate::ForkSource {
        run_id: source,
        step: 2,
    };
    let fork = crate::RunForked {
        run: queued(2, 20).id,
        sequence: 2,
        function: "charge".into(),
        code: "v2".into(),
        source: origin,
        origins: vec![crate::OriginRange {
            through: 1,
            origin: source,
        }],
    };
    t.create_fork(&fork, at(20), &by(3)).unwrap();
    t.journal(
        fork.run,
        at(20),
        &by(3),
        &Recorded::ForkFrom {
            code: fork.code.clone(),
            source: origin,
        },
    )
    .unwrap();
    t.carry_step(fork.run, 1, source).unwrap();
    t.journal(
        fork.run,
        at(20),
        &by(3),
        &Recorded::Carried {
            position: 1,
            origin: source,
        },
    )
    .unwrap();
    let mut expected = queued(2, 20);
    expected.code = "v2".into();
    expected.steps = 1;
    expected.created_at = at(20);
    expected.forked_from = Some(origin);
    expected.created_by = by(3);
    assert_eq!(read_run(t, fork.run), expected);
    assert_eq!(read_run(t, source), before);
    assert_eq!(t.recorded_origin(fork.run, 1).unwrap(), Some(source));
    assert_eq!(t.step(fork.run, 1).unwrap(), t.step(source, 1).unwrap());
    assert!(t.create_fork(&fork, at(21), &by(4)).is_err());
    assert!(t.carry_step(fork.run, 1, source).is_err());
    assert_eq!(read_run(t, fork.run), expected);
}

/// The relabel setter moves a run to another label and sets its lost leases to 0; with `ended`, a
/// running run is queued due then, with no lease, its execution ended by a relabel, until a claim;
/// a queued run keeps its due time and retry. Lists by label follow, and the journal reads the
/// relabel as told.
fn relabels(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let id = running(t, 1);
    t.lose_lease(id, 4).unwrap();
    let before = read_run(t, id);
    let recorded = Recorded::Relabelled {
        from: "v1".into(),
        to: "v2".into(),
        ended: true,
    };
    t.journal(id, at(500), &by(3), &recorded).unwrap();
    t.relabel(id, "v2", Some(at(500))).unwrap();
    let after = read_run(t, id);
    assert_eq!(
        after,
        Run {
            code: "v2".into(),
            status: Status::Queued,
            due_at: Some(at(500)),
            lease_until: None,
            lost_leases: 0,
            relabelled: true,
            ..before.clone()
        },
        "a running run relabelled"
    );
    let (rows, _) = read_rows(t, id, None, 0, 200);
    assert_eq!(
        rows,
        [JournalRow {
            number: 1,
            at: at(500),
            by: by(3),
            recorded,
        }],
        "the journal keeps the relabel as told"
    );
    t.claim(id, 2, at(20_000), 10, &by(4)).unwrap();
    assert!(!read_run(t, id).relabelled, "a claim clears the mark");

    let mut waiting = queued(2, 300);
    waiting.retry = Some(RetryTarget::Body);
    waiting.lost_leases = 3;
    t.create_run(&waiting).unwrap();
    let recorded = Recorded::Relabelled {
        from: "v1".into(),
        to: "v3".into(),
        ended: false,
    };
    t.journal(waiting.id, at(600), &by(3), &recorded).unwrap();
    t.relabel(waiting.id, "v3", None).unwrap();
    assert_eq!(
        read_run(t, waiting.id),
        Run {
            code: "v3".into(),
            lost_leases: 0,
            ..waiting.clone()
        },
        "a queued run keeps its due time and retry"
    );
    let row = read_rows(t, waiting.id, None, 0, 200).0.remove(0);
    assert_eq!(row.recorded, recorded, "no execution ended");
    let queued_now = read_run(t, waiting.id);
    assert!(
        t.relabel(waiting.id, "v4", Some(at(700))).is_err(),
        "a run that is not running has no execution to end"
    );
    assert_eq!(
        read_run(t, waiting.id),
        queued_now,
        "a refused relabel changes nothing"
    );
    let token: IncarnationToken = "00000000000000000000000000000001".parse().unwrap();
    for (code, expected) in [("v1", vec![]), ("v2", vec![id]), ("v3", vec![waiting.id])] {
        let filter = RunFilter {
            code: Some(code.into()),
            ..RunFilter::default()
        };
        let page = list_runs(t, token, &filter, None, None).unwrap();
        let ids: Vec<_> = page.runs.into_iter().map(|run| run.id).collect();
        assert_eq!(ids, expected, "runs on {code}");
    }
    let lost = queued(3, 300).id;
    assert!(
        t.relabel(lost, "v2", None).is_err(),
        "a run that does not exist"
    );
}

/// What an explanation reads beside the run: how many runs of a label an execution holds, by
/// the claim's rule at its edges, and the latest journal entry that queued a run.
fn explain_reads(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    // Runs 1 and 6 each hold a 10-second lease until 10,100, as `running` claims them, both by
    // one executor: each run it holds counts.
    running(t, 1);
    running(t, 6);
    let other = |n: u32, function: &str, code: &str| Run {
        function: function.into(),
        code: code.into(),
        ..queued(n, 100)
    };
    for (n, function, code) in [(2, "charge", "v2"), (3, "refund", "v1")] {
        let run = other(n, function, code);
        t.create_run(&run).unwrap();
        t.claim(run.id, 1, at(10_100), 10, &by(2)).unwrap();
    }
    t.create_run(&queued(4, 100)).unwrap();
    for (now, opened, expected) in [
        (10_099, 0, 2),
        (10_100, 0, 0),
        // Opened at 5,000, a 10-second lease is protected until 15,000.
        (14_999, 5_000, 2),
        (15_000, 5_000, 0),
    ] {
        let held = t.held("charge", "v1", at(now), at(opened)).unwrap();
        assert_eq!(held, expected, "at {now}, opened at {opened}");
    }
    assert_eq!(t.held("charge", "v3", at(0), at(0)).unwrap(), 0);

    let id = queued(5, 100).id;
    t.create_run(&queued(5, 100)).unwrap();
    assert!(t.queued_because(id).is_err(), "a run with no journal");
    assert!(
        t.journal_length(id).is_err(),
        "a run with no journal has no length"
    );
    let error = body_error();
    let because = [
        (
            Recorded::Created {
                function: "charge".into(),
                code: "v1".into(),
            },
            QueuedBecause::Created,
        ),
        (
            Recorded::ForkFrom {
                code: "v1".into(),
                source: crate::ForkSource {
                    run_id: queued(1, 100).id,
                    step: 2,
                },
            },
            QueuedBecause::Forked,
        ),
        (
            Recorded::Carried {
                position: 1,
                origin: queued(1, 100).id,
            },
            QueuedBecause::Forked,
        ),
        (
            Recorded::ForkTo {
                run: queued(7, 100).id,
                step: 2,
            },
            QueuedBecause::Forked,
        ),
        (
            Recorded::Claimed {
                execution: 1,
                lease_until: at(900),
                lost_leases: None,
            },
            QueuedBecause::Forked,
        ),
        (Recorded::Released, QueuedBecause::Released),
        (
            Recorded::StepBegan {
                position: 1,
                deadline: None,
            },
            QueuedBecause::Released,
        ),
        (Recorded::Slept { due_at: at(940) }, QueuedBecause::Slept),
        (
            Recorded::Claimed {
                execution: 2,
                lease_until: at(945),
                lost_leases: None,
            },
            QueuedBecause::Slept,
        ),
        (
            Recorded::StepFailed {
                position: 1,
                error: error.clone(),
                due_at: Some(at(950)),
            },
            QueuedBecause::Retried,
        ),
        (
            Recorded::Relabelled {
                from: "v1".into(),
                to: "v2".into(),
                ended: false,
            },
            QueuedBecause::Relabelled,
        ),
        (
            Recorded::StepFailed {
                position: 1,
                error: error.clone(),
                due_at: None,
            },
            QueuedBecause::Relabelled,
        ),
        (
            Recorded::BodyFailed {
                error: error.clone(),
                due_at: at(990),
            },
            QueuedBecause::Retried,
        ),
        (
            Recorded::StepCompleted { position: 1 },
            QueuedBecause::Retried,
        ),
        (Recorded::Completed, QueuedBecause::Retried),
        (
            Recorded::Failed {
                error,
                lost_leases: None,
            },
            QueuedBecause::Retried,
        ),
    ];
    for (recorded, expected) in because {
        t.journal(id, at(1_000), &by(3), &recorded).unwrap();
        assert_eq!(
            t.queued_because(id).unwrap(),
            expected,
            "after {recorded:?}"
        );
    }
}

/// A sleep queues its running run until its due time, with no lease, and marks its open step; it
/// touches no other run, and is refused for a queued run, a step with an output or a failure, a
/// missing step beside an open one, and a step that sleeps already, each leaving the store as it
/// was.
fn sleeps(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let id = running(t, 1);
    let other = running(t, 2);
    for run in [id, other] {
        t.begin_step(run, &step(1)).unwrap();
    }
    // A body failure and two lost leases in a row, which a sleep keeps, each in its own counter.
    t.terminal_failure_reported(id, true).unwrap();
    t.lose_lease(id, 2).unwrap();
    let other_run = read_run(t, other);
    let mut run = read_run(t, id);
    assert_eq!((run.body_failures, run.lost_leases), (1, 2));
    t.sleep(id, 1, at(70_000))
        .expect("a sleep touches its own run and step");
    run.status = Status::Queued;
    run.due_at = Some(at(70_000));
    run.lease_until = None;
    assert_eq!(read_run(t, id), run, "queued until the due time, no lease");
    let sleeping = Step {
        sleep_until: Some(at(70_000)),
        deadline: None,
        ..step(1)
    };
    assert_eq!(
        t.step(id, 1).unwrap(),
        sleeping,
        "the step sleeps until then"
    );
    assert_eq!(read_run(t, other), other_run, "the other run untouched");
    assert_eq!(
        t.step(other, 1).unwrap(),
        step(1),
        "the other step untouched"
    );

    // Queued, with a step that does not sleep yet: release the other run.
    t.release(other, at(10_200)).unwrap();
    let released = read_run(t, other);
    assert!(t.sleep(other, 1, at(80_000)).is_err(), "a queued run");
    assert_eq!(read_run(t, other), released, "a queued run stays as it was");
    assert_eq!(
        t.step(other, 1).unwrap(),
        step(1),
        "its step does not sleep"
    );

    t.claim(id, 2, at(80_000), 10, &by(2)).unwrap();
    let woken = read_run(t, id);
    assert!(t.sleep(id, 1, at(90_000)).is_err(), "a step sleeps once");
    assert!(t.sleep(id, 2, at(90_000)).is_err(), "a missing step");
    assert_eq!(read_run(t, id), woken, "refusals leave the run running");
    assert_eq!(t.step(id, 1).unwrap(), sleeping, "and its sleep's due time");
    t.complete_step(id, 1, b"null").unwrap();
    t.begin_step(id, &step(2)).unwrap();
    t.complete_step(id, 2, b"2").unwrap();
    let completed = read_run(t, id);
    assert!(
        t.sleep(id, 2, at(90_000)).is_err(),
        "a step with an outcome"
    );
    assert_eq!(
        read_run(t, id),
        completed,
        "an outcome's refusal changes nothing"
    );
    let done = Step {
        output: Some(b"2".to_vec()),
        ..step(2)
    };
    assert_eq!(t.step(id, 2).unwrap(), done, "nor the step");

    // A step with a final failure, then a sleep of a step that is not the open one.
    t.begin_step(id, &step(3)).unwrap();
    let error = step_error(&step(3), Some("final"));
    t.fail_step(id, 3, &error, true).unwrap();
    let failed = (read_run(t, id), t.step(id, 3).unwrap());
    assert!(t.sleep(id, 3, at(90_000)).is_err(), "a failed step");
    assert_eq!(
        (read_run(t, id), t.step(id, 3).unwrap()),
        failed,
        "a failure's refusal changes nothing"
    );
    t.begin_step(id, &step(4)).unwrap();
    let open = (
        read_run(t, id),
        t.step(id, 3).unwrap(),
        t.step(id, 4).unwrap(),
    );
    assert!(t.sleep(id, 3, at(90_000)).is_err(), "not the open step");
    assert!(t.sleep(id, 5, at(90_000)).is_err(), "a missing step");
    assert_eq!(
        (
            read_run(t, id),
            t.step(id, 3).unwrap(),
            t.step(id, 4).unwrap()
        ),
        open,
        "nor does another step's"
    );
}

/// A function's run timeout and a run's deadline are set by their companions; a run with a
/// deadline is listed by it, the earliest first, then by run ID as text, until it ends; a queued
/// run fails as a running one does. A missing function or run, a deadline set twice and one on a
/// running run are refused, each leaving the store as it was.
fn deadlines(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let mut function = Function {
        definition: Definition {
            name: "charge".into(),
            code: "v1".into(),
            triggers: Vec::new(),
            max_attempts: None,
            first_delay_seconds: None,
            max_delay_seconds: None,
            run_timeout_seconds: None,
            step_timeout_seconds: None,
        },
        put_at: at(1),
        put_by: by(1),
    };
    t.put_function(&function).unwrap();
    t.set_run_timeout("charge", 31_622_400).unwrap();
    function.definition.run_timeout_seconds = Some(31_622_400);
    assert_eq!(t.function("charge").unwrap(), Some(function.clone()));
    assert!(
        t.set_run_timeout("refund", 60).is_err(),
        "a missing function"
    );
    assert_eq!(t.function("refund").unwrap(), None);
    // A put replaces the timeout with its own: none, before its companion.
    function.definition.run_timeout_seconds = None;
    t.put_function(&function).unwrap();
    assert_eq!(t.function("charge").unwrap(), Some(function));

    // Runs 1 to 4 queued, 5 running; 2 and 3 share a deadline, and 4 has none.
    let ids: Vec<RunId> = (1..=4)
        .map(|n| {
            let run = queued(n, 100);
            t.create_run(&run).unwrap();
            run.id
        })
        .collect();
    for (id, deadline) in [(ids[2], 3_000), (ids[0], 5_000), (ids[1], 3_000)] {
        t.set_deadline(id, at(deadline)).unwrap();
    }
    let held = queued(5, 100);
    t.create_run(&held).unwrap();
    t.set_deadline(held.id, at(4_000)).unwrap();
    t.claim(held.id, 1, at(10_100), 10, &by(2)).unwrap();
    let expected = vec![
        (ids[1], at(3_000)),
        (ids[2], at(3_000)),
        (held.id, at(4_000)),
        (ids[0], at(5_000)),
    ];
    assert_eq!(t.deadlines(10).unwrap(), expected, "by deadline, then ID");
    assert_eq!(t.deadlines(2).unwrap(), expected[..2], "at most the limit");
    assert_eq!(read_run(t, ids[1]).deadline, Some(at(3_000)));

    let before = read_run(t, ids[1]);
    assert!(t.set_deadline(ids[1], at(9_000)).is_err(), "fixed once set");
    assert_eq!(read_run(t, ids[1]), before);
    let before = read_run(t, held.id);
    assert!(t.set_deadline(held.id, at(9_000)).is_err(), "a running run");
    assert_eq!(read_run(t, held.id), before);
    // One with no deadline: refused for running alone.
    t.claim(ids[3], 1, at(10_100), 10, &by(2)).unwrap();
    let before = read_run(t, ids[3]);
    assert_eq!(before.deadline, None);
    assert!(
        t.set_deadline(ids[3], at(9_000)).is_err(),
        "a running run with no deadline"
    );
    assert_eq!(read_run(t, ids[3]), before);
    let missing = queued(9, 100).id;
    assert!(t.set_deadline(missing, at(9_000)).is_err(), "a missing run");
    assert!(t.run(missing).unwrap().is_none());

    // A queued run in a retry fails with no due time and no retry; a held one with no lease.
    t.claim(ids[1], 1, at(10_100), 10, &by(2)).unwrap();
    t.retry(ids[1], &body_error(), at(20_000), RetryTarget::Body)
        .unwrap();
    let mut run = read_run(t, ids[1]);
    assert_eq!(
        (run.status, run.retry),
        (Status::Queued, Some(RetryTarget::Body))
    );
    let error = RunError {
        code: Some("ironflowx.run_timed_out".into()),
        message: "timed out".into(),
        step: None,
    };
    t.fail_run(ids[1], &error, at(30_000)).unwrap();
    run.status = Status::Failed;
    run.error = Some(error.clone());
    run.ended_at = Some(at(30_000));
    (run.due_at, run.retry) = (None, None);
    assert_eq!(read_run(t, ids[1]), run, "a queued run fails");
    t.fail_run(held.id, &error, at(30_000)).unwrap();
    let held = read_run(t, held.id);
    assert_eq!((held.status, held.lease_until), (Status::Failed, None));
    assert!(t.fail_run(held.id, &error, at(40_000)).is_err(), "ended");
    assert_eq!(
        read_run(t, held.id),
        held,
        "a refused failure changes nothing"
    );
    assert_eq!(
        t.deadlines(10).unwrap(),
        [(ids[2], at(3_000)), (ids[0], at(5_000))],
        "an ended run is not listed"
    );
}

/// The step timeout setter; a begin's deadline, which a begin again clears; and the timed-out
/// mark, which a claim clears (T5, T15).
fn step_timeouts(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let mut function = Function {
        definition: Definition {
            name: "charge".into(),
            code: "v1".into(),
            triggers: Vec::new(),
            max_attempts: None,
            first_delay_seconds: None,
            max_delay_seconds: None,
            run_timeout_seconds: Some(60),
            step_timeout_seconds: None,
        },
        put_at: at(1),
        put_by: by(1),
    };
    t.put_function(&function).unwrap();
    t.set_step_timeout("charge", 86_400).unwrap();
    function.definition.step_timeout_seconds = Some(86_400);
    assert_eq!(t.function("charge").unwrap(), Some(function.clone()));
    assert!(
        t.set_step_timeout("refund", 30).is_err(),
        "a missing function"
    );
    assert_eq!(t.function("refund").unwrap(), None);
    // A put replaces the timeout with its own: none, before its companion.
    function.definition.step_timeout_seconds = None;
    t.put_function(&function).unwrap();
    assert_eq!(t.function("charge").unwrap(), Some(function));

    let open = |execution| Step {
        once: false,
        execution,
        ..step(1)
    };
    let id = running(t, 1);
    t.begin_step(id, &open(1)).unwrap();
    t.set_step_deadline(id, 1, at(5_000)).unwrap();
    let timed = Step {
        deadline: Some(at(5_000)),
        ..open(1)
    };
    assert_eq!(t.step(id, 1).unwrap(), timed, "a begin's deadline");
    let before = read_run(t, id);
    assert!(
        t.set_step_deadline(id, 1, at(6_000)).is_err(),
        "a step that has one"
    );
    assert!(
        t.set_step_deadline(id, 2, at(6_000)).is_err(),
        "a step not begun"
    );
    assert_eq!(t.step(id, 1).unwrap(), timed, "a refusal changes nothing");
    assert_eq!(read_run(t, id), before);
    // Begun again by a later execution: no deadline until its companion sets one.
    t.release(id, at(200)).unwrap();
    t.claim(id, 2, at(10_200), 10, &by(2)).unwrap();
    t.begin_step(id, &open(2)).unwrap();
    assert_eq!(t.step(id, 1).unwrap(), open(2), "begun again, it has none");
    t.set_step_deadline(id, 1, at(7_000)).unwrap();
    assert_eq!(t.step(id, 1).unwrap().deadline, Some(at(7_000)));

    // Each refusal of a step without a deadline, for one reason.
    fn refused(
        t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>),
        id: RunId,
        position: u32,
        why: &str,
    ) {
        let before = (read_run(t, id), t.step(id, position).unwrap());
        assert!(
            t.set_step_deadline(id, position, at(9_000)).is_err(),
            "{why}"
        );
        let after = (read_run(t, id), t.step(id, position).unwrap());
        assert_eq!(after, before, "{why}: a refusal changes nothing");
    }
    let queued_run = running(t, 2);
    t.begin_step(queued_run, &open(1)).unwrap();
    t.release(queued_run, at(200)).unwrap();
    refused(t, queued_run, 1, "a queued run");
    let superseded = running(t, 3);
    t.begin_step(superseded, &open(1)).unwrap();
    t.claim(superseded, 2, at(10_200), 10, &by(3)).unwrap();
    refused(t, superseded, 1, "a step another execution began");
    let earlier = running(t, 4);
    t.begin_step(earlier, &open(1)).unwrap();
    t.begin_step(
        earlier,
        &Step {
            once: false,
            ..step(2)
        },
    )
    .unwrap();
    refused(t, earlier, 1, "a step that is not the last");
    let resolved = running(t, 5);
    t.begin_step(resolved, &open(1)).unwrap();
    t.complete_step(resolved, 1, b"1").unwrap();
    refused(t, resolved, 1, "a step with an outcome");
    let failed = running(t, 6);
    t.begin_step(failed, &open(1)).unwrap();
    let error = step_error(&open(1), Some("declined"));
    t.fail_step(failed, 1, &error, true).unwrap();
    refused(t, failed, 1, "a step with a recorded failure");

    // A run's end takes its open step's deadline, which counts no more: fire's index holds no
    // ended run. A step recorded before keeps its own.
    let ended = running(t, 7);
    t.begin_step(ended, &open(1)).unwrap();
    t.set_step_deadline(ended, 1, at(4_000)).unwrap();
    t.complete_step(ended, 1, b"1").unwrap();
    let second = Step {
        once: false,
        ..step(2)
    };
    t.begin_step(ended, &second).unwrap();
    t.set_step_deadline(ended, 2, at(8_000)).unwrap();
    t.fail_run(ended, &step_error(&second, None), at(9_000))
        .unwrap();
    assert_eq!(
        t.step(ended, 2).unwrap().deadline,
        None,
        "an ended run's open step"
    );
    assert_eq!(
        t.step(ended, 1).unwrap().deadline,
        Some(at(4_000)),
        "a step recorded before"
    );
    // A last step recorded, completed or failed for good, keeps its deadline too.
    for (n, failed) in [(8, false), (9, true)] {
        let ended = running(t, n);
        t.begin_step(ended, &open(1)).unwrap();
        t.set_step_deadline(ended, 1, at(4_000)).unwrap();
        let error = step_error(&open(1), None);
        if failed {
            t.fail_step(ended, 1, &error, true).unwrap();
        } else {
            t.complete_step(ended, 1, b"1").unwrap();
        }
        t.fail_run(ended, &error, at(9_000)).unwrap();
        let kept = t.step(ended, 1).unwrap().deadline;
        assert_eq!(
            kept,
            Some(at(4_000)),
            "a recorded last step, failed: {failed}"
        );
    }
    let other = t.step(id, 1).unwrap().deadline;
    assert_eq!(
        other,
        Some(at(7_000)),
        "another run's open step keeps its own"
    );

    let before = read_run(t, id);
    assert!(t.time_out(id).is_err(), "a running run");
    assert_eq!(read_run(t, id), before, "a refusal changes nothing");
    t.retry(
        id,
        &step_error(&open(2), None),
        at(20_000),
        RetryTarget::Step(1),
    )
    .unwrap();
    let before = read_run(t, id);
    t.time_out(id).unwrap();
    assert_eq!(
        read_run(t, id),
        Run {
            timed_out: true,
            ..before
        },
        "a queued run timed out"
    );
    t.claim(id, 3, at(30_000), 10, &by(2)).unwrap();
    assert!(!read_run(t, id).timed_out, "a claim clears the mark");
}

/// Run `n` of `function`, with the run deadline `run_deadline` if any, held with a lease of
/// `lease` seconds by the execution that began its step 1 last, after `failures` retries of it,
/// that begin's deadline `deadline`.
#[allow(clippy::too_many_arguments)]
fn timed_step(
    t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>),
    n: u32,
    function: &str,
    run_deadline: Option<i64>,
    lease: u32,
    failures: u32,
    deadline: i64,
) -> RunId {
    // Sequence runs against ID, so an order that follows creation is not one by ID.
    let run = Run {
        function: function.into(),
        sequence: u64::from(100 - n),
        ..queued(n, 100)
    };
    t.create_run(&run).unwrap();
    if let Some(at_) = run_deadline {
        t.set_deadline(run.id, at(at_)).unwrap();
    }
    let begin = |execution| Step {
        once: false,
        execution,
        ..step(1)
    };
    let lease_until = at(100 + i64::from(lease) * 1_000);
    t.claim(run.id, 1, lease_until, lease, &by(2)).unwrap();
    t.begin_step(run.id, &begin(1)).unwrap();
    for e in 1..=failures {
        let error = step_error(&begin(e), Some("declined"));
        t.retry(run.id, &error, at(200), RetryTarget::Step(1))
            .unwrap();
        t.claim(run.id, e + 1, lease_until, lease, &by(2)).unwrap();
        t.begin_step(run.id, &begin(e + 1)).unwrap();
    }
    t.set_step_deadline(run.id, 1, at(deadline)).unwrap();
    run.id
}

/// Which step deadlines count, each with its effective deadline, the earliest first, then by run
/// ID (T9; `ExecutionView::step_deadlines`).
fn counting_step_deadlines(
    t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>),
) {
    for (name, max_attempts) in [("charge", Some(3)), ("refund", None)] {
        let function = Function {
            definition: Definition {
                name: name.into(),
                code: "v1".into(),
                triggers: Vec::new(),
                max_attempts,
                first_delay_seconds: None,
                max_delay_seconds: None,
                run_timeout_seconds: None,
                step_timeout_seconds: None,
            },
            put_at: at(1),
            put_by: by(1),
        };
        t.put_function(&function).unwrap();
    }
    let (now, opened) = (at(50_000), at(0));
    // Counted: a 10-second lease protects each until 10,000; a 60-second one until 60,000.
    let late = timed_step(t, 11, "charge", None, 10, 0, 20_000);
    let retried = timed_step(t, 12, "charge", None, 10, 1, 12_000);
    let protected = timed_step(t, 13, "charge", None, 10, 0, 3_000);
    let long_lease = timed_step(t, 14, "charge", None, 60, 0, 15_000);
    let default_policy = timed_step(t, 15, "refund", None, 10, 8, 30_000);
    let tie = timed_step(t, 16, "charge", None, 10, 0, 3_000);
    let run_ahead = timed_step(t, 17, "charge", Some(50_001), 10, 0, 40_000);
    // A final timeout fires too (T5): the last attempt, of a policy and of the default one, and a
    // once step.
    let last = timed_step(t, 21, "charge", None, 10, 2, 1_000);
    let default_last = timed_step(t, 22, "refund", None, 10, 9, 1_000);
    let once = running(t, 28);
    t.begin_step(once, &step(1)).unwrap();
    t.set_step_deadline(once, 1, at(1_000)).unwrap();
    // Not counted, each for one reason.
    timed_step(t, 23, "charge", Some(50_000), 10, 0, 1_000);
    let released = timed_step(t, 24, "charge", None, 10, 0, 1_000);
    t.release(released, at(300)).unwrap();
    let resolved = timed_step(t, 25, "charge", None, 10, 0, 1_000);
    t.complete_step(resolved, 1, b"1").unwrap();
    let failed = timed_step(t, 29, "charge", None, 10, 0, 1_000);
    let error = step_error(&step(1), Some("declined"));
    t.fail_step(failed, 1, &error, true).unwrap();
    let superseded = timed_step(t, 26, "charge", None, 10, 0, 1_000);
    t.claim(superseded, 2, at(10_100), 10, &by(3)).unwrap();
    let earlier = timed_step(t, 27, "charge", None, 10, 0, 1_000);
    t.begin_step(
        earlier,
        &Step {
            once: false,
            ..step(2)
        },
    )
    .unwrap();
    // Made last, with the lowest ID: a tie is ordered by ID, not by when it was written.
    let first_by_id = timed_step(t, 10, "charge", None, 10, 0, 3_000);

    let expected = vec![
        (first_by_id, 1, at(10_000)),
        (protected, 1, at(10_000)),
        (tie, 1, at(10_000)),
        (last, 1, at(10_000)),
        (default_last, 1, at(10_000)),
        (once, 1, at(10_000)),
        (retried, 1, at(12_000)),
        (late, 1, at(20_000)),
        (default_policy, 1, at(30_000)),
        (run_ahead, 1, at(40_000)),
        (long_lease, 1, at(60_000)),
    ];
    assert_eq!(
        t.step_deadlines(now, opened, 20).unwrap(),
        expected,
        "by effective deadline, then ID"
    );
    assert_eq!(
        t.step_deadlines(now, opened, 2).unwrap(),
        expected[..2],
        "at most the limit"
    );
    assert_eq!(
        t.step_deadlines(now, opened, 1).unwrap(),
        expected[..1],
        "a tie's lowest ID first"
    );
    // An open at the end of time: the open plus the lease saturates, so each is due then, by ID.
    let mut ends = expected.clone();
    ends.sort_by_key(|&(id, ..)| id.to_string());
    for due in &mut ends {
        due.2 = at(i64::MAX);
    }
    assert_eq!(
        t.step_deadlines(now, at(i64::MAX - 1), 20).unwrap(),
        ends,
        "the open plus the lease saturates"
    );
    // Opened long before, no lease protects them: each at its stored deadline.
    let stored = vec![
        (last, 1, at(1_000)),
        (default_last, 1, at(1_000)),
        (once, 1, at(1_000)),
        (first_by_id, 1, at(3_000)),
        (protected, 1, at(3_000)),
        (tie, 1, at(3_000)),
        (retried, 1, at(12_000)),
        (long_lease, 1, at(15_000)),
        (late, 1, at(20_000)),
        (default_policy, 1, at(30_000)),
        (run_ahead, 1, at(40_000)),
    ];
    assert_eq!(
        t.step_deadlines(now, at(-100_000), 20).unwrap(),
        stored,
        "the open's protection is from its time"
    );
    // Opened so long before that every deadline is past the open plus the longest lease: each is
    // its own effective deadline, which an index read in stored order gives, the same steps left
    // out for the same reasons.
    let long_before = at(-10_000_000);
    assert_eq!(
        t.step_deadlines(now, long_before, 20).unwrap(),
        stored,
        "past the cutoff"
    );
    assert_eq!(
        t.step_deadlines(now, long_before, 2).unwrap(),
        stored[..2],
        "past the cutoff, at most the limit"
    );
    // At the run's own deadline, its run timeout fails it alone.
    assert_eq!(
        t.step_deadlines(at(50_001), opened, 20).unwrap(),
        expected
            .iter()
            .copied()
            .filter(|&(id, ..)| id != run_ahead)
            .collect::<Vec<_>>(),
        "a run whose deadline has passed"
    );
}

/// Each way an execution ends clears its open step's deadline, which counted only while that
/// execution held the run (D175, D178): a release, a retry of the step or of the body, a relabel
/// that ends it, a claim that takes the run again, and the run's failure. A relabel that ends
/// none, and a renewal, keep it; so does a step recorded before.
fn execution_ends(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let open = Step {
        once: false,
        ..step(2)
    };
    for (n, end) in [
        (1, "release"),
        (2, "step retry"),
        (3, "body retry"),
        (4, "relabel that ends it"),
        (5, "claim"),
        (6, "failure"),
        (7, "relabel that ends none"),
        (8, "renewal"),
    ] {
        let id = running(t, n);
        t.begin_step(id, &step(1)).unwrap();
        t.set_step_deadline(id, 1, at(3_000)).unwrap();
        t.complete_step(id, 1, b"1").unwrap();
        t.begin_step(id, &open).unwrap();
        t.set_step_deadline(id, 2, at(5_000)).unwrap();
        match end {
            "release" => t.release(id, at(400)).unwrap(),
            "step retry" => t
                .retry(id, &step_error(&open, None), at(400), RetryTarget::Step(2))
                .unwrap(),
            "body retry" => t
                .retry(id, &body_error(), at(400), RetryTarget::Body)
                .unwrap(),
            "relabel that ends it" => t.relabel(id, "v2", Some(at(400))).unwrap(),
            "claim" => t.claim(id, 2, at(20_000), 10, &by(3)).unwrap(),
            "failure" => t.fail_run(id, &body_error(), at(400)).unwrap(),
            "relabel that ends none" => t.relabel(id, "v2", None).unwrap(),
            _ => t.renew(id, at(20_000)).unwrap(),
        }
        let kept = n >= 7;
        assert_eq!(
            (
                t.step(id, 2).unwrap().deadline,
                t.step(id, 1).unwrap().deadline
            ),
            (kept.then_some(at(5_000)), Some(at(3_000))),
            "{end}"
        );
        let listed = t.step_deadlines(at(0), at(0), 10).unwrap();
        assert_eq!(
            listed.iter().any(|&(run, ..)| run == id),
            kept,
            "{end}: {listed:?}"
        );
    }
}
