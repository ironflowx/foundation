//! What the engine's execution operations ask of the ledger and answer for it: requests as
//! commands, outcomes as answers. It holds no rule of its own; refusals map as events' do.

use ironflowx_cell::Outcome;
use ironflowx_core::Timestamp;
use ironflowx_execution::{
    self as execution, Begun, Command, Definition, Origin, RunFilter, Status,
};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, Explanation, FailRunRequest, FailRunResponse,
    FailStepRequest, FailStepResponse, Function, HeartbeatRequest, HeartbeatResponse, JournalEntry,
    JournalKind, ListRunsRequest, ListedError, Next, PutFunctionRequest, PutFunctionResponse,
    RelabelRunRequest, RelabelRunResponse, ReleaseRunRequest, Run, RunEnd, RunError, RunStatus,
    RunSummary, StartRunRequest, StartRunResponse, StepRef,
};

use crate::events::refused;

/// What to do about a call whose outcome is unknown.
pub(crate) const PUT_IF_UNKNOWN: &str = "reopen the engine, then put again only if this definition should still replace the current \
     one: another put may have landed since";
pub(crate) const START_KEYED_IF_UNKNOWN: &str = "reopen the engine, then start again with the same \
     idempotency key: it answers the run that landed, if one did";
pub(crate) const FORK_KEYED_IF_UNKNOWN: &str = "reopen the engine, then fork again with the same \
     idempotency key: an engine that takes fork keys answers the run that landed, if one did; one \
     reopened on a build before fork keys ignores the key, so check first what landed";
pub(crate) const FORK_IF_UNKNOWN: &str = "reopen the engine, then check first what landed: a retry \
     without an idempotency key forks again";
pub(crate) const START_IF_UNKNOWN: &str = "reopen the engine, then check first what landed: a retry \
     without an idempotency key starts a second run";
pub(crate) const CLAIM_IF_UNKNOWN: &str =
    "reopen the engine, then claim again: the run of a lost claim waits for its lease's deadline";
pub(crate) const RELABEL_IF_UNKNOWN: &str =
    "reopen the engine and read the run before relabelling again: the relabel may have landed";
pub(crate) const LEASE_IF_UNKNOWN: &str =
    "reopen the engine, then send the same call again with the same lease: it repeats no work";

pub(crate) fn put(req: PutFunctionRequest) -> Command {
    Command::PutFunction(Definition {
        name: req.name,
        code: req.code,
        triggers: req.triggers,
        max_attempts: req.max_attempts,
        first_delay_seconds: req.first_delay_seconds,
        max_delay_seconds: req.max_delay_seconds,
        run_timeout_seconds: req.run_timeout_seconds,
        step_timeout_seconds: req.step_timeout_seconds,
    })
}

pub(crate) fn start(req: StartRunRequest) -> Command {
    Command::StartRun {
        function: req.function,
        input: req.input,
        idempotency_key: req.idempotency_key,
    }
}

pub(crate) fn relabel(req: RelabelRunRequest) -> Command {
    Command::Relabel {
        run: req.run_id,
        code: req.code,
        if_unheld: req.if_unheld,
    }
}

pub(crate) fn run_filter(req: &ListRunsRequest) -> RunFilter {
    RunFilter {
        function: req.function.clone(),
        code: req.code.clone(),
        status: req.status.map(|s| match s {
            RunStatus::Queued => Status::Queued,
            RunStatus::Running => Status::Running,
            RunStatus::Completed => Status::Completed,
            RunStatus::Failed => Status::Failed,
        }),
        event_id: req.event_id.clone(),
    }
}

pub(crate) fn claim(req: ClaimRunRequest) -> Command {
    Command::Claim {
        functions: req.functions,
        lease_seconds: req.lease_seconds,
        wait_seconds: req.wait_seconds,
    }
}

pub(crate) fn begin(req: BeginStepRequest) -> Command {
    Command::BeginStep {
        lease: req.lease,
        position: req.position,
        name: req.name,
        once: req.once,
        input: req.input,
        sleep_seconds: req.sleep_seconds,
        sleep_until: req.sleep_until,
        timeout_seconds: req.timeout_seconds,
    }
}

pub(crate) fn complete_step(req: CompleteStepRequest) -> Command {
    Command::CompleteStep {
        lease: req.lease,
        position: req.position,
        output: req.output,
    }
}

pub(crate) fn complete(req: CompleteRunRequest) -> Command {
    Command::Complete {
        lease: req.lease,
        steps: req.steps,
        output: req.output,
    }
}

pub(crate) fn fail_step(req: FailStepRequest) -> Command {
    Command::FailStep {
        lease: req.lease,
        position: req.position,
        code: req.code,
        message: req.message,
        final_failure: req.final_failure,
        retry_after_seconds: req.retry_after_seconds,
    }
}

pub(crate) fn fail_run(req: FailRunRequest) -> Command {
    Command::FailRun {
        lease: req.lease,
        failed_step: req.failed_step,
        code: req.code,
        message: req.message,
        final_failure: req.final_failure,
        retry_after_seconds: req.retry_after_seconds,
    }
}

pub(crate) fn heartbeat(req: HeartbeatRequest) -> Command {
    Command::Heartbeat { leases: req.leases }
}

pub(crate) fn release(req: ReleaseRunRequest) -> Command {
    Command::Release { lease: req.lease }
}

/// An execution command's outcome: the ledger answers each command with its own kind.
pub(crate) fn outcome(o: Outcome) -> execution::Outcome {
    match o {
        Outcome::Execution(o) => o,
        Outcome::Events(_) => unreachable!("a command answers as execution rules do"),
    }
}

pub(crate) fn put_answer(o: execution::Outcome) -> PutFunctionResponse {
    let execution::Outcome::FunctionPut { function, changed } = o else {
        unreachable!("a put answers FunctionPut: {o:?}")
    };
    PutFunctionResponse {
        function: self::function(function),
        changed,
    }
}

pub(crate) fn start_answer(o: execution::Outcome) -> StartRunResponse {
    let execution::Outcome::RunStarted { run, duplicate } = o else {
        unreachable!("a start answers RunStarted: {o:?}")
    };
    StartRunResponse {
        run_id: run,
        duplicate,
    }
}

pub(crate) fn claim_answer(o: execution::Outcome) -> Option<Claim> {
    let execution::Outcome::Claimed(claim) = o else {
        unreachable!("a claim answers Claimed: {o:?}")
    };
    claim.map(|c| {
        let (event, input) = match c.origin {
            Origin::Event(e) => (Some(crate::events::event(e)), None),
            Origin::Input(input) => (None, Some(input)),
        };
        Claim {
            lease: c.lease,
            function: c.function,
            code: c.code,
            input,
            lease_until: c.lease_until,
            renew_after_seconds: c.renew_after_seconds,
            event,
        }
    })
}

pub(crate) fn begin_answer(o: execution::Outcome) -> BeginStepResponse {
    let execution::Outcome::StepBegun(begun) = o else {
        unreachable!("a begin answers StepBegun: {o:?}")
    };
    match begun {
        Begun::Run {
            attempt,
            timeout_at,
        } => BeginStepResponse::Run {
            attempt,
            timeout_at,
        },
        Begun::Completed { output } => BeginStepResponse::Completed { output },
        Begun::Failed { error } => BeginStepResponse::Failed {
            error: self::error(error),
        },
        Begun::Ended(end) => BeginStepResponse::Ended(self::end(end)),
        Begun::Sleeping { due_at } => BeginStepResponse::Sleeping { due_at },
    }
}

pub(crate) fn complete_step_answer(o: execution::Outcome) -> CompleteStepResponse {
    match o {
        execution::Outcome::StepCompleted { output } => CompleteStepResponse::Completed { output },
        execution::Outcome::StepFailed { error } => CompleteStepResponse::Failed {
            error: self::error(error),
        },
        o => unreachable!("a step's completion answers its step's outcome: {o:?}"),
    }
}

pub(crate) fn complete_answer(o: execution::Outcome) -> RunEnd {
    let execution::Outcome::RunEnded(end) = o else {
        unreachable!("a run's completion answers RunEnded: {o:?}")
    };
    self::end(end)
}

pub(crate) fn fail_step_answer(o: execution::Outcome) -> FailStepResponse {
    match o {
        execution::Outcome::Retried { due_at } => FailStepResponse::Retry { due_at },
        execution::Outcome::StepCompleted { output } => FailStepResponse::Completed { output },
        execution::Outcome::StepFailed { error } => FailStepResponse::Failed {
            error: self::error(error),
        },
        o => unreachable!("a step failure answers retry or a recorded outcome: {o:?}"),
    }
}

pub(crate) fn fail_run_answer(o: execution::Outcome) -> FailRunResponse {
    match o {
        execution::Outcome::Retried { due_at } => FailRunResponse::Retry { due_at },
        execution::Outcome::RunEnded(end) => FailRunResponse::Ended(self::end(end)),
        o => unreachable!("a run failure answers retry or ended: {o:?}"),
    }
}

/// Each refused lease through the engine's one mapping, as an emit's item.
pub(crate) fn heartbeat_answer(o: execution::Outcome) -> HeartbeatResponse {
    let execution::Outcome::Renewed(results) = o else {
        unreachable!("a heartbeat answers Renewed: {o:?}")
    };
    HeartbeatResponse {
        results: results.into_iter().map(|r| r.map_err(refused)).collect(),
    }
}

pub(crate) fn release_answer(o: execution::Outcome) -> Timestamp {
    let execution::Outcome::Released { due_at } = o else {
        unreachable!("a release answers Released: {o:?}")
    };
    due_at
}

pub(crate) fn relabel_answer(o: execution::Outcome) -> RelabelRunResponse {
    let execution::Outcome::Relabelled { run, changed } = o else {
        unreachable!("a relabel answers Relabelled: {o:?}")
    };
    RelabelRunResponse {
        run: self::run(run),
        changed,
    }
}

fn end(end: execution::RunEnd) -> RunEnd {
    RunEnd {
        run_id: end.run,
        status: status(end.status),
        error: end.error.map(error),
    }
}

fn error(e: execution::RunError) -> RunError {
    RunError {
        code: e.code,
        message: e.message,
        step: e.step.map(|s| StepRef {
            position: s.position,
            name: s.name,
        }),
    }
}

const fn status(status: Status) -> RunStatus {
    match status {
        Status::Queued => RunStatus::Queued,
        Status::Running => RunStatus::Running,
        Status::Completed => RunStatus::Completed,
        Status::Failed => RunStatus::Failed,
    }
}

pub(crate) fn function(f: execution::Function) -> Function {
    let d = f.definition;
    Function {
        name: d.name,
        code: d.code,
        triggers: d.triggers,
        max_attempts: d.max_attempts,
        first_delay_seconds: d.first_delay_seconds,
        max_delay_seconds: d.max_delay_seconds,
        put_at: f.put_at,
        put_by: f.put_by,
        run_timeout_seconds: d.run_timeout_seconds,
        step_timeout_seconds: d.step_timeout_seconds,
    }
}

pub(crate) fn summary(r: execution::RunSummary) -> RunSummary {
    RunSummary {
        run_id: r.id,
        function: r.function,
        code: r.code,
        status: status(r.status),
        event_id: r.event,
        created_at: r.created_at,
        created_by: r.created_by,
        due_at: r.due_at,
        execution: r.execution,
        lease_until: r.lease_until,
        steps: r.steps,
        step: r.step,
        lost_leases: r.lost_leases,
        error: r.error.map(|e| ListedError {
            code: e.code,
            step: e.step.map(|s| StepRef {
                position: s.position,
                name: s.name,
            }),
        }),
        ended_at: r.ended_at,
        body_failures: r.body_failures,
    }
}

pub(crate) fn run(r: execution::Run) -> Run {
    let (event_id, input) = match r.origin {
        Origin::Event(id) => (Some(id), None),
        Origin::Input(input) => (None, Some(input)),
    };
    Run {
        forked_from: r.forked_from.map(|f| ironflowx_proto::ForkSource {
            run_id: f.run_id,
            step: f.step,
        }),
        run_id: r.id,
        function: r.function,
        code: r.code,
        status: status(r.status),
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
        output: r.output,
        error: r.error.map(error),
        ended_at: r.ended_at,
        event_id,
        deadline: r.deadline,
        step_deadline: r.step_deadline,
        journal_length: r.journal_length,
    }
}

/// An explanation as the wire carries it: its reason by name, and each of its facts set.
pub(crate) fn explanation(e: execution::Explanation) -> Explanation {
    use execution::Reason as R;
    let step_ref = |s: execution::StepRef| StepRef {
        position: s.position,
        name: s.name,
    };
    let mut out = Explanation {
        run_id: e.run,
        status: status(e.status),
        reason: e.reason.as_str().to_owned(),
        code: e.code,
        since: None,
        queued_because: None,
        function_code: None,
        leased_on_label: None,
        due_at: None,
        step: None,
        attempt: None,
        max_attempts: None,
        error: None,
        execution: None,
        held_by: None,
        lease_until: None,
        step_deadline: None,
        claimable_at: None,
        lost_leases: None,
        max_lost_leases: None,
        ended_at: None,
        forked_from: e.forked_from.map(|s| ironflowx_proto::ForkSource {
            run_id: s.run_id,
            step: s.step,
        }),
        deadline: e.deadline,
        next: e
            .next
            .into_iter()
            .map(|n| Next {
                operation: n.operation.to_owned(),
                request: n.request,
                scope: n.scope,
                effect: n.effect,
            })
            .collect(),
    };
    match e.reason {
        R::WaitingForClaim {
            since,
            queued_because,
            function_code,
            leased_on_label,
        } => {
            out.since = Some(since);
            out.queued_because = Some(queued_because.as_str().to_owned());
            out.function_code = function_code;
            out.leased_on_label = Some(leased_on_label);
        }
        R::RetryDelay {
            due_at,
            step,
            attempt,
            max_attempts,
            error: e,
        } => {
            out.due_at = Some(due_at);
            out.step = step.map(step_ref);
            out.attempt = Some(attempt);
            out.max_attempts = Some(max_attempts);
            out.error = Some(error(e));
        }
        R::Sleeping { due_at, step } => {
            out.due_at = Some(due_at);
            out.step = Some(step_ref(step));
        }
        R::Leased {
            execution,
            held_by,
            lease_until,
            step,
            step_deadline,
        } => {
            out.execution = Some(execution);
            out.held_by = Some(held_by);
            out.lease_until = Some(lease_until);
            out.step_deadline = step_deadline;
            out.step = step.map(step_ref);
        }
        R::LeaseLapsed {
            lease_until,
            claimable_at,
            lost_leases,
            max_lost_leases,
            function_code,
            leased_on_label,
            step,
        } => {
            out.lease_until = Some(lease_until);
            out.claimable_at = Some(claimable_at);
            out.lost_leases = Some(lost_leases);
            out.max_lost_leases = Some(max_lost_leases);
            out.function_code = function_code;
            out.leased_on_label = Some(leased_on_label);
            out.step = step.map(step_ref);
        }
        R::Completed {
            ended_at,
            execution,
        } => {
            out.ended_at = Some(ended_at);
            out.execution = Some(execution);
        }
        R::Failed {
            ended_at,
            error: e,
            execution,
        } => {
            out.ended_at = Some(ended_at);
            out.error = Some(error(e));
            out.execution = Some(execution);
        }
    }
    out
}

pub(crate) fn journal_entry(e: execution::JournalEntry) -> JournalEntry {
    use execution::JournalKind as K;
    let kind = match e.kind {
        K::ForkTo { run, step } => JournalKind::ForkTo { run, step },
        K::ForkFrom {
            function,
            code,
            origin,
            source,
            deadline,
        } => {
            let (event_id, input) = match origin {
                Origin::Event(id) => (Some(id), None),
                Origin::Input(input) => (None, Some(input)),
            };
            JournalKind::ForkFrom {
                function,
                code,
                input,
                event_id,
                source: ironflowx_proto::ForkSource {
                    run_id: source.run_id,
                    step: source.step,
                },
                deadline,
            }
        }
        K::Carried {
            position,
            name,
            once,
            input,
            output,
            error: failure,
            origin,
        } => JournalKind::Carried {
            position,
            name,
            once,
            input,
            output,
            error: failure.map(error),
            origin,
        },
        K::Created {
            function,
            code,
            origin,
            deadline,
        } => {
            let (event_id, input) = match origin {
                Origin::Event(id) => (Some(id), None),
                Origin::Input(input) => (None, Some(input)),
            };
            JournalKind::Created {
                function,
                code,
                input,
                event_id,
                deadline,
            }
        }
        K::Claimed {
            execution,
            lease_until,
            lost_leases,
        } => JournalKind::Claimed {
            execution,
            lease_until,
            lost_leases,
        },
        K::Released { execution, due_at } => JournalKind::Released { execution, due_at },
        K::Relabelled {
            from,
            to,
            execution,
        } => JournalKind::Relabelled {
            from,
            to,
            execution,
        },
        K::StepBegan {
            execution,
            position,
            name,
            once,
            input,
            sleep_until,
            deadline,
        } => JournalKind::StepBegan {
            execution,
            position,
            name,
            once,
            input,
            sleep_until,
            deadline,
        },
        K::StepCompleted {
            execution,
            position,
            output,
        } => JournalKind::StepCompleted {
            execution,
            position,
            output,
        },
        K::StepFailed {
            execution,
            position,
            error: e,
            attempt,
            due_at,
        } => JournalKind::StepFailed {
            execution,
            position,
            error: error(e),
            attempt,
            due_at,
        },
        K::BodyFailed {
            execution,
            error: e,
            attempt,
            due_at,
        } => JournalKind::BodyFailed {
            execution,
            error: error(e),
            attempt,
            due_at,
        },
        K::Completed { execution, output } => JournalKind::Completed { execution, output },
        K::Failed {
            execution,
            error: e,
            lost_leases,
            body_failures,
        } => JournalKind::Failed {
            execution,
            error: error(e),
            lost_leases,
            body_failures,
        },
    };
    JournalEntry {
        number: e.number,
        at: e.at,
        by: e.by,
        kind,
    }
}
