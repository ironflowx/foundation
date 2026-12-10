//! Why a run is where it is, and what would move it (architecture.md, "Explain"). [`explain`]
//! reads committed state and the two times a claim reads, nothing else (O4, OPR-11).

use ironflowx_core::{Emitter, RunId, Scope, SequencedTime, Timestamp};

use crate::{
    DEFAULT_MAX_ATTEMPTS, Error, ExecutionView, ForkSource, Function, MAX_LOST_LEASES, Origin,
    Refusal, RetryTarget, Run, RunError, Status, StepRef, TOO_MANY_STEPS, has_room, lapses_at,
    open_deadline, refused,
};

/// The entry that last left a run queued, as a waiting run's `queued_because` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedBecause {
    Created,
    Released,
    /// A step's or the body's failure, to be retried.
    Retried,
    Relabelled,
    /// The run is a fork, created queued.
    Forked,
    /// A sleep queued it, and its due time has come.
    Slept,
}

impl QueuedBecause {
    /// Its name on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Released => "released",
            Self::Retried => "retried",
            Self::Relabelled => "relabelled",
            Self::Forked => "forked",
            Self::Slept => "slept",
        }
    }
}

/// Which of seven situations a run is in, with that situation's facts. Exactly one matches any
/// run; the set is exhaustive here and open on the wire (O4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// Queued and due: `since` its due time. `function_code` when the function's label differs
    /// from the run's; `leased_on_label`, how many runs of its function and label an execution
    /// holds (O6).
    WaitingForClaim {
        since: Timestamp,
        queued_because: QueuedBecause,
        function_code: Option<String>,
        leased_on_label: u64,
    },
    /// Queued, due ahead: a failure of `step`, or of the body when `None`, being retried.
    RetryDelay {
        due_at: Timestamp,
        step: Option<StepRef>,
        attempt: u32,
        max_attempts: u32,
        error: RunError,
    },
    /// Queued, due ahead: the open `step` is a sleep, due then. Nothing fires for it: a claim
    /// takes the run once it is due (T1).
    Sleeping {
        due_at: Timestamp,
        step: StepRef,
    },
    /// Running, and a claim may not take it: an execution holds it, with `step` open, if one is,
    /// and that step's deadline, if this execution's begin set one.
    Leased {
        execution: u32,
        held_by: Emitter,
        lease_until: Timestamp,
        step: Option<StepRef>,
        step_deadline: Option<Timestamp>,
    },
    /// Running, and a claim may take it, from `claimable_at` (O16).
    LeaseLapsed {
        lease_until: Timestamp,
        claimable_at: Timestamp,
        lost_leases: u32,
        max_lost_leases: u32,
        function_code: Option<String>,
        leased_on_label: u64,
        step: Option<StepRef>,
    },
    Completed {
        ended_at: Timestamp,
        execution: u32,
    },
    Failed {
        ended_at: Timestamp,
        error: RunError,
        execution: u32,
    },
}

impl Reason {
    /// Its name on the wire.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::WaitingForClaim { .. } => "waiting_for_claim",
            Self::RetryDelay { .. } => "retry_delay",
            Self::Sleeping { .. } => "sleeping",
            Self::Leased { .. } => "leased",
            Self::LeaseLapsed { .. } => "lease_lapsed",
            Self::Completed { .. } => "completed",
            Self::Failed { .. } => "failed",
        }
    }
}

/// An operation that would move the run, ready to send: its whole request as JSON text, the
/// scope it needs and its effect in one sentence (O7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Next {
    /// The operation's name, as the operation table gives it.
    pub operation: &'static str,
    pub request: String,
    pub scope: Scope,
    pub effect: String,
}

/// A run's situation and what would move it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    pub run: RunId,
    pub status: Status,
    /// The run's code label.
    pub code: String,
    pub reason: Reason,
    /// The run a fork was made from and the first step it may perform again, whatever its reason;
    /// `None` for a run that is not a fork.
    pub forked_from: Option<ForkSource>,
    /// The run's deadline, whatever its reason; `None` for a run with none. One that has passed
    /// and not fired is a fact, not a reason: the run stays where a claim would find it (T11).
    pub deadline: Option<Timestamp>,
    pub next: Vec<Next>,
}

/// Explains a run at `now`, the event time a claim would read, for a ledger opened at `opened`:
/// the reason follows from its status and the claim rule's own predicate ([`lapses_at`]), so an
/// explanation and a claim cannot disagree on when the run is due (OPR-4); a claim that picks it
/// still checks its journal's room (D188). An unknown run ID, or one that does not
/// parse, is `NotFound`.
///
/// # Errors
///
/// `NotFound`, or the view's error.
///
/// # Panics
///
/// If the store holds a run its status does not fit: queued with no due time, queued due ahead
/// with no retry and no open step, running with no lease or, held, with no holder, retrying with
/// no error, ended with no end time, or failed with no error; or a run waiting for a claim, in a
/// retry delay or with a lapsed lease whose function it lacks, which no command removes.
pub fn explain<V: ExecutionView>(
    view: &V,
    id: &str,
    now: SequencedTime,
    opened: SequencedTime,
) -> Result<Explanation, Error<V::Error>> {
    let (now, opened) = (now.timestamp(), opened.timestamp());
    let not_found = || refused(Refusal::not_found("run not found"));
    let id: RunId = id.parse().map_err(|_| not_found())?;
    let run = view.run(id).map_err(Error::Store)?.ok_or_else(not_found)?;
    let store = Error::Store;
    let mut next = Vec::new();
    let reason = match run.status {
        Status::Queued => {
            let due_at = run.due_at.expect("a queued run is due");
            if due_at <= now {
                let function_code = function_code(view, &run)?;
                next.extend(relabel_offer(view, &run, function_code.as_deref())?);
                Reason::WaitingForClaim {
                    since: due_at,
                    queued_because: view.queued_because(run.id).map_err(store)?,
                    function_code,
                    leased_on_label: held(view, &run, now, opened)?,
                }
            } else if run.retry.is_none() {
                // Only a retry and a sleep queue a run due ahead; a sleep leaves no retry target.
                Reason::Sleeping {
                    due_at,
                    step: open_step(&run).expect("a sleeping run's sleep is its open step"),
                }
            } else {
                retry_delay(view, &run, due_at)?
            }
        }
        Status::Running => {
            let claimable_at = lapses_at(&run, opened).expect("a running run has a lease");
            let lease_until = run.lease_until.expect("a running run has a lease");
            if claimable_at <= now {
                let function_code = function_code(view, &run)?;
                next.extend(relabel_offer(view, &run, function_code.as_deref())?);
                Reason::LeaseLapsed {
                    lease_until,
                    claimable_at,
                    lost_leases: run.lost_leases,
                    max_lost_leases: MAX_LOST_LEASES,
                    function_code,
                    leased_on_label: held(view, &run, now, opened)?,
                    step: open_step(&run),
                }
            } else {
                Reason::Leased {
                    execution: run.execution,
                    held_by: run.claimed_by.clone().expect("a running run was claimed"),
                    lease_until,
                    step: open_step(&run),
                    step_deadline: open_deadline(view, &run)?,
                }
            }
        }
        Status::Completed => Reason::Completed {
            ended_at: run.ended_at.expect("an ended run has an end time"),
            execution: run.execution,
        },
        Status::Failed => {
            let error = run.error.clone().expect("a failed run has an error");
            next.extend(fork_offer(view, &run, &error)?);
            Reason::Failed {
                ended_at: run.ended_at.expect("an ended run has an end time"),
                error,
                execution: run.execution,
            }
        }
    };
    Ok(Explanation {
        run: run.id,
        status: run.status,
        forked_from: run.forked_from,
        deadline: run.deadline,
        code: run.code,
        reason,
        next,
    })
}

/// The run's function: a run is created only of a function, and no command removes one.
fn run_function<V: ExecutionView>(view: &V, run: &Run) -> Result<Function, Error<V::Error>> {
    let function = view.function(&run.function).map_err(Error::Store)?;
    Ok(function.expect("a run's function is stored"))
}

/// The function's label, when it differs from the run's.
fn function_code<V: ExecutionView>(view: &V, run: &Run) -> Result<Option<String>, Error<V::Error>> {
    let code = run_function(view, run)?.definition.code;
    Ok((code != run.code).then_some(code))
}

fn held<V: ExecutionView>(
    view: &V,
    run: &Run,
    now: Timestamp,
    opened: Timestamp,
) -> Result<u64, Error<V::Error>> {
    view.held(&run.function, &run.code, now, opened)
        .map_err(Error::Store)
}

/// A relabel to the function's label, with `if_unheld`, so a change of label sent while an
/// execution holds the run is refused (O17).
/// [`relabel_next`], when the run's journal has room for the relabel's entry outside the
/// engine's reserve: one into it is refused (`journal numbers are used up`), so none is offered
/// (OPR-5, D188).
fn relabel_offer<V: ExecutionView>(
    view: &V,
    run: &Run,
    function_code: Option<&str>,
) -> Result<Option<Next>, Error<V::Error>> {
    if function_code.is_none()
        || !has_room(view.journal_length(run.id).map_err(Error::Store)?, 1, true)
    {
        return Ok(None);
    }
    Ok(relabel_next(run, function_code))
}

fn relabel_next(run: &Run, function_code: Option<&str>) -> Option<Next> {
    let code = function_code?;
    // A run ID and a code label hold nothing JSON escapes (`is_label`).
    let request = format!(
        r#"{{"run_id":"{}","code":"{code}","if_unheld":true}}"#,
        run.id
    );
    Some(Next {
        operation: "RelabelRun",
        request,
        scope: Scope::Write,
        effect: format!("moves the run to code label {code}, unless an execution holds it by then"),
    })
}

/// The step a failed run's fork starts at (architecture.md, "Explain"): 1 after
/// `ironflowx.too_many_steps`; else the step the error names, of a step's final failure, a step
/// order or an unknown outcome; else the last step begun, when it is open, as
/// `ironflowx.executor_lost` or a body failure may leave it; else one past the last step, which
/// has an outcome. Only the last step begun can be open, so every step before the one returned
/// has an outcome, and the fork is not refused for want of one (OPR-5).
fn fork_from<V: ExecutionView>(
    view: &V,
    run: &Run,
    error: &RunError,
) -> Result<u32, Error<V::Error>> {
    if error.code.as_deref() == Some(TOO_MANY_STEPS) {
        return Ok(1);
    }
    if let Some(step) = &error.step {
        return Ok(step.position);
    }
    let n = run.steps;
    if n > 0 && !view.step(run.id, n).map_err(Error::Store)?.resolved() {
        return Ok(n);
    }
    Ok(n + 1)
}

/// [`fork_next`], when the failed run's journal has room for the fork's entry on it: an ended
/// run needs no reserve, but one at the last journal number is refused (`journal numbers are
/// used up`), so none is offered (OPR-5, D188).
fn fork_offer<V: ExecutionView>(
    view: &V,
    run: &Run,
    error: &RunError,
) -> Result<Option<Next>, Error<V::Error>> {
    if !has_room(view.journal_length(run.id).map_err(Error::Store)?, 1, false) {
        return Ok(None);
    }
    fork_next(view, run, error).map(Some)
}

/// A fork of a failed run from [`fork_from`]'s step, on the function's label: its effect says
/// when the step it begins with is `once`, since the fork begins it again (O11).
fn fork_next<V: ExecutionView>(
    view: &V,
    run: &Run,
    error: &RunError,
) -> Result<Next, Error<V::Error>> {
    let from = fork_from(view, run, error)?;
    // A run ID holds nothing JSON escapes.
    let request = format!(r#"{{"run_id":"{}","from_step":{from}}}"#, run.id);
    let given = match run.origin {
        Origin::Event(_) => "event",
        Origin::Input(_) => "input",
    };
    let mut effect = format!(
        "makes a new run from step {from}, on the function's code label, with this run's {given}"
    );
    match from {
        1 => {}
        2 => effect.push_str(" and its outcome of step 1"),
        _ => effect.push_str(&format!(" and its outcomes of steps 1 to {}", from - 1)),
    }
    if from <= run.steps {
        let step = view.step(run.id, from).map_err(Error::Store)?;
        if step.once {
            effect.push_str(&format!(
                ", and begins the once step {from} {:?} again",
                step.name
            ));
        }
    }
    Ok(Next {
        operation: "ForkRun",
        request,
        scope: Scope::Write,
        effect,
    })
}

fn retry_delay<V: ExecutionView>(
    view: &V,
    run: &Run,
    due_at: Timestamp,
) -> Result<Reason, Error<V::Error>> {
    let policy = run_function(view, run)?.definition.max_attempts;
    let max_attempts = policy.unwrap_or(DEFAULT_MAX_ATTEMPTS);
    let (step, attempt) = match run.retry {
        Some(RetryTarget::Step(position)) => {
            let step = view.step(run.id, position).map_err(Error::Store)?;
            let name = step.name;
            (Some(StepRef { position, name }), step.failures)
        }
        Some(RetryTarget::Body) | None => (None, run.body_failures),
    };
    Ok(Reason::RetryDelay {
        due_at,
        step,
        attempt,
        max_attempts,
        error: run.error.clone().expect("a retried run has an error"),
    })
}

fn open_step(run: &Run) -> Option<StepRef> {
    let name = run.step.clone()?;
    Some(StepRef {
        position: run.steps,
        name,
    })
}
