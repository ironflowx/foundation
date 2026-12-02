//! Internal and unstable execution-table test helpers for this repository.

mod memory;

pub use memory::{MemoryTables, summary};

use std::fmt::Debug;

use ironflowx_core::{Emitter, IncarnationToken, RunId, Timestamp};

use crate::{
    Definition, ExecutionTables, ExecutionView, Function, JournalEntry, JournalKind, Noted, Origin,
    RetryTarget, Run, RunError, RunFilter, Status, Step, StepRef, list_runs,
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
    claims(&mut make());
    run_sequence_bounds(&mut make());
    runs_by_code(&mut make());
    journals(&mut make());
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
            ("charge".into(), "v1".into()),
            ("refund".into(), "v1".into())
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
        [("refund".into(), "v1".into())],
        "old triggers removed only for the replaced function"
    );
    assert_eq!(
        t.triggered("order.refunded").unwrap(),
        [("charge".into(), "v2".into())],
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

/// The journal setter numbers each run's entries from 1 and stamps each from the run as it
/// stands before its change; the read gives the run's and the steps' inputs and outputs.
fn journals(t: &mut (impl ExecutionTables<Error: Debug> + ExecutionView<Error: Debug>)) {
    let run = queued(1, 100);
    let id = run.id;
    let other = running(t, 2);
    t.create_run(&run).unwrap();
    let mut n = 0;
    let mut note = |t: &mut _, noted: Noted| {
        n += 1;
        journal(t, id, at(n), &by(n as u32), &noted);
    };
    note(t, Noted::Created { code: "v0".into() });
    note(
        t,
        Noted::Claimed {
            execution: 1,
            lease_until: at(10_100),
        },
    );
    t.claim(id, 1, at(10_100), 10, &by(2)).unwrap();
    // A begin names its execution, which the entry keeps over the run row's (here 1).
    note(
        t,
        Noted::StepBegan {
            execution: 3,
            position: 1,
        },
    );
    let first = step(1);
    t.begin_step(id, &first).unwrap();
    note(t, Noted::StepCompleted { position: 1 });
    t.complete_step(id, 1, b"{ }").unwrap();
    let second = Step {
        once: false,
        input: None,
        ..step(2)
    };
    t.begin_step(id, &second).unwrap();
    let declined = step_error(&second, Some("declined"));
    note(
        t,
        Noted::StepFailed {
            position: 2,
            error: declined.clone(),
            final_failure: false,
            due_at: Some(at(500)),
        },
    );
    t.retry(id, &declined, at(500), RetryTarget::Step(2))
        .unwrap();
    // A second failure of the step is its second attempt.
    t.claim(id, 2, at(20_000), 10, &by(3)).unwrap();
    note(
        t,
        Noted::StepFailed {
            position: 2,
            error: declined.clone(),
            final_failure: true,
            due_at: None,
        },
    );
    t.fail_step(id, 2, &declined, true).unwrap();
    note(
        t,
        Noted::BodyFailed {
            error: body_error(),
            due_at: at(600),
        },
    );
    t.retry(id, &body_error(), at(600), RetryTarget::Body)
        .unwrap();
    // A claim of a running run is a lost lease, and shows the run's count.
    t.claim(id, 3, at(30_000), 10, &by(3)).unwrap();
    t.lose_lease(id, 4).unwrap();
    note(
        t,
        Noted::Claimed {
            execution: 4,
            lease_until: at(40_000),
        },
    );
    t.claim(id, 4, at(40_000), 10, &by(3)).unwrap();
    note(t, Noted::Released);
    t.release(id, at(9)).unwrap();
    t.claim(id, 5, at(50_000), 10, &by(3)).unwrap();
    note(
        t,
        Noted::Failed {
            error: body_error(),
            lost_leases: true,
        },
    );
    // A final failure outside any step counts before the run's failure is noted.
    t.terminal_failure_reported(id, true).unwrap();
    note(
        t,
        Noted::Failed {
            error: body_error(),
            lost_leases: false,
        },
    );
    note(t, Noted::Completed);
    t.complete_run(id, b"[ ]", at(12)).unwrap();

    let entry = |number: u64, kind| JournalEntry {
        number,
        at: at(number.try_into().unwrap()),
        by: by(number.try_into().unwrap()),
        kind,
    };
    let expected = vec![
        entry(
            1,
            JournalKind::Created {
                sequence: 1,
                function: "charge".into(),
                code: "v0".into(),
                origin: run.origin.clone(),
            },
        ),
        entry(
            2,
            JournalKind::Claimed {
                execution: 1,
                lease_until: at(10_100),
                lost_leases: None,
            },
        ),
        entry(
            3,
            JournalKind::StepBegan {
                execution: 3,
                position: 1,
                name: first.name.clone(),
                once: true,
                input: first.input.clone(),
            },
        ),
        entry(
            4,
            JournalKind::StepCompleted {
                execution: 1,
                position: 1,
                output: b"{ }".to_vec(),
            },
        ),
        entry(
            5,
            JournalKind::StepFailed {
                execution: 1,
                position: 2,
                error: declined.clone(),
                attempt: 1,
                final_failure: false,
                due_at: Some(at(500)),
            },
        ),
        entry(
            6,
            JournalKind::StepFailed {
                execution: 2,
                position: 2,
                error: declined,
                attempt: 2,
                final_failure: true,
                due_at: None,
            },
        ),
        entry(
            7,
            JournalKind::BodyFailed {
                execution: 2,
                error: body_error(),
                attempt: 1,
                due_at: at(600),
            },
        ),
        entry(
            8,
            JournalKind::Claimed {
                execution: 4,
                lease_until: at(40_000),
                lost_leases: Some(4),
            },
        ),
        entry(
            9,
            JournalKind::Released {
                execution: 4,
                due_at: at(9),
            },
        ),
        entry(
            10,
            JournalKind::Failed {
                execution: 5,
                error: body_error(),
                lost_leases: Some(4),
                body_failures: 1,
            },
        ),
        entry(
            11,
            JournalKind::Failed {
                execution: 5,
                error: body_error(),
                lost_leases: None,
                body_failures: 2,
            },
        ),
        entry(
            12,
            JournalKind::Completed {
                execution: 5,
                output: b"[ ]".to_vec(),
            },
        ),
    ];
    assert_eq!(
        t.journal(id, 0, 200).unwrap(),
        expected,
        "the whole journal"
    );
    assert_eq!(
        t.journal(id, 2, 3).unwrap(),
        expected[2..5],
        "entries after a number, up to the limit"
    );
    assert_eq!(t.journal(id, 12, 200).unwrap(), [], "none after the last");
    assert_eq!(
        t.journal(id, u64::MAX, 200).unwrap(),
        [],
        "none after the greatest"
    );
    assert_eq!(
        t.journal(other, 0, 200).unwrap(),
        [],
        "another run's journal"
    );
    let missing = queued(3, 300).id;
    let made = t.append_journal(missing, at(1), &by(1), &Noted::Released);
    assert!(made.is_err(), "no journal entry for a missing run");

    // A failure's attempt is its own step's: here between steps that failed more.
    let three = queued(4, 400);
    t.create_run(&three).unwrap();
    let three = three.id;
    let mut execution = 1;
    t.claim(three, execution, at(10_000), 10, &by(1)).unwrap();
    for (position, failures) in [(1, 2), (2, 0), (3, 3)] {
        let begun = Step {
            once: false,
            ..step(position)
        };
        t.begin_step(three, &begun).unwrap();
        let error = step_error(&begun, None);
        for _ in 0..failures {
            t.retry(three, &error, at(500), RetryTarget::Step(position))
                .unwrap();
            execution += 1;
            t.claim(three, execution, at(10_000), 10, &by(1)).unwrap();
        }
    }
    let error = step_error(&step(2), None);
    let noted = Noted::StepFailed {
        position: 2,
        error: error.clone(),
        final_failure: true,
        due_at: None,
    };
    journal(t, three, at(1), &by(1), &noted);
    let attempts: Vec<_> = t
        .journal(three, 0, 200)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    let failed = JournalKind::StepFailed {
        execution,
        position: 2,
        error,
        attempt: 1,
        final_failure: true,
        due_at: None,
    };
    assert_eq!(attempts, [failed], "step 2's first failure");
    let never = Noted::StepFailed {
        position: 9,
        error: body_error(),
        final_failure: true,
        due_at: None,
    };
    let made = t.append_journal(three, at(2), &by(1), &never);
    assert!(made.is_err(), "no attempt for a step the run lacks");

    // An entry whose output its step or run lacks is a store that has failed.
    let four = queued(5, 500);
    t.create_run(&four).unwrap();
    t.claim(four.id, 1, at(10_000), 10, &by(1)).unwrap();
    t.begin_step(four.id, &step(1)).unwrap();
    journal(
        t,
        four.id,
        at(1),
        &by(1),
        &Noted::StepCompleted { position: 1 },
    );
    assert!(t.journal(four.id, 0, 200).is_err(), "a step's output lost");
    let five = queued(6, 600);
    t.create_run(&five).unwrap();
    journal(t, five.id, at(1), &by(1), &Noted::Completed);
    assert!(t.journal(five.id, 0, 200).is_err(), "a run's output lost");
}

fn journal(
    t: &mut impl ExecutionTables<Error: Debug>,
    run: crate::RunId,
    at: Timestamp,
    by: &Emitter,
    noted: &Noted,
) {
    t.append_journal(run, at, by, noted).unwrap();
}

#[cfg(test)]
#[test]
fn memory_tables_follow_the_contract() {
    run(MemoryTables::default);
}
