//! A run's journal: the entries about it, in commit order (D140). [`fold`](crate::fold) works
//! out each entry's [`Noted`] row and passes it to [`ExecutionTables::append_journal`]; the
//! tables number it and stamp it as that setter says. [`get_run_journal`] reads it back and
//! [`replay`] adds it up to the run it describes.

use ironflowx_core::{Emitter, RunId, Timestamp};

use crate::{
    DEFAULT_PAGE, Error, ExecutionView, LEASE_SECONDS, Origin, Refusal, RetryTarget, Run, RunError,
    Status, refused,
};

/// One entry of a run's journal: a change to the run, numbered from 1 in its run, with the time
/// and attribution of the record that made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    pub number: u64,
    pub at: Timestamp,
    pub by: Emitter,
    pub kind: JournalKind,
}

/// What an entry records. A lease renewal is not an entry (D141).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalKind {
    /// An event or a direct start created the run.
    Created {
        sequence: u64,
        function: String,
        code: String,
        origin: Origin,
    },
    /// A claim took the run. `lost_leases` is the run's new count when the claim took it while it
    /// was running, a lost lease.
    Claimed {
        execution: u32,
        lease_until: Timestamp,
        lost_leases: Option<u32>,
    },
    /// The executor gave the run back; it is due at `due_at`.
    Released {
        execution: u32,
        due_at: Timestamp,
    },
    /// A step was begun for the first time, or again by a later execution: its first begin's
    /// name, `once` mark and input.
    StepBegan {
        execution: u32,
        position: u32,
        name: String,
        once: bool,
        input: Option<Vec<u8>>,
    },
    StepCompleted {
        execution: u32,
        position: u32,
        output: Vec<u8>,
    },
    /// A failure of a step was reported, or the engine failed a `once` step whose outcome is
    /// unknown. Final when it is the step's outcome; otherwise retried at `due_at`.
    StepFailed {
        execution: u32,
        position: u32,
        error: RunError,
        attempt: u32,
        final_failure: bool,
        due_at: Option<Timestamp>,
    },
    /// A failure outside any step was reported, and the run is retried at `due_at`.
    BodyFailed {
        execution: u32,
        error: RunError,
        attempt: u32,
        due_at: Timestamp,
    },
    Completed {
        execution: u32,
        output: Vec<u8>,
    },
    /// The run ended with an error, an executor's or the engine's. `lost_leases` when the last
    /// lost lease ended it; `body_failures`, the failures outside any step the run ended with,
    /// which the report of a final one counted, and no entry of its own records (D141).
    Failed {
        execution: u32,
        error: RunError,
        lost_leases: Option<u32>,
        body_failures: u32,
    },
}

/// A journal entry as [`fold`](crate::fold) works it out from a stored entry and its record: what
/// the tables are told. They hold the rest, as [`ExecutionTables::append_journal`] says, and keep
/// each input and output once, in the run's or the step's row.
///
/// [`ExecutionTables::append_journal`]: crate::ExecutionTables::append_journal
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Noted {
    /// The run's function, origin and sequence are its row's; its label at creation is here.
    Created {
        code: String,
    },
    Claimed {
        execution: u32,
        lease_until: Timestamp,
    },
    /// Due at the record's time.
    Released,
    /// The step's name, `once` mark and input are its row's.
    StepBegan {
        execution: u32,
        position: u32,
    },
    /// The output is the step's row's.
    StepCompleted {
        position: u32,
    },
    StepFailed {
        position: u32,
        error: RunError,
        final_failure: bool,
        due_at: Option<Timestamp>,
    },
    BodyFailed {
        error: RunError,
        due_at: Timestamp,
    },
    /// The output is the run's row's.
    Completed,
    /// `lost_leases`: the engine failed the run for its lost leases, whose count is the run's.
    Failed {
        error: RunError,
        lost_leases: bool,
    },
}

/// A journal entry as the tables hold it: the [`Noted`] row `fold` passed, numbered and stamped.
/// `execution`, `attempt` and `lost_leases` mean what [`ExecutionTables::append_journal`] says,
/// for the kinds that have them.
///
/// [`ExecutionTables::append_journal`]: crate::ExecutionTables::append_journal
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRow {
    pub number: u64,
    pub at: Timestamp,
    pub by: Emitter,
    pub execution: u32,
    pub attempt: u32,
    pub lost_leases: Option<u32>,
    pub noted: Noted,
}

/// The first page of a run's journal, oldest first, of the default page size. An unknown run ID,
/// or one that does not parse, is `NotFound`.
///
/// # Errors
///
/// `NotFound`, or the view's error.
pub fn get_run_journal<V: ExecutionView>(
    view: &V,
    id: &str,
) -> Result<Vec<JournalEntry>, Error<V::Error>> {
    let not_found = || refused(Refusal::not_found("run not found"));
    let id: RunId = id.parse().map_err(|_| not_found())?;
    if view.run(id).map_err(Error::Store)?.is_none() {
        // Entries left without their run are a store that lost a row, not an unknown run.
        view.journal(id, 0, 1).map_err(Error::Store)?;
        return Err(not_found());
    }
    view.journal(id, 0, DEFAULT_PAGE).map_err(Error::Store)
}

/// The engine's failures that no executor reported, so no report reset the run's counts before
/// them: the others reach a run through `FailRun`.
const UNREPORTED: [&str; 3] = [
    crate::STEP_ORDER,
    crate::TOO_MANY_STEPS,
    crate::EXECUTOR_LOST,
];

/// The run `entries` add up to, applied in order from its `created` entry: what [`get_run`]
/// reads, but its lease's deadline, which a renewal moves and no entry records (OPR-1). It shares
/// no code with `fold`'s tables, so a journal that misses a change does not replay to the run.
///
/// [`get_run`]: crate::get_run
///
/// # Panics
///
/// If the first entry is not `created`, or a later one is: two journals end to end are not one.
pub fn replay(run: RunId, entries: impl IntoIterator<Item = JournalEntry>) -> Run {
    let mut entries = entries.into_iter();
    let first = entries.next().expect("a journal starts with its run");
    let JournalKind::Created {
        sequence,
        function,
        code,
        origin,
    } = first.kind
    else {
        panic!("a journal starts with `created`");
    };
    let mut r = Run {
        id: run,
        sequence,
        function,
        code,
        status: Status::Queued,
        origin,
        created_at: first.at,
        created_by: first.by,
        due_at: Some(first.at),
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
    };
    for JournalEntry { at, by, kind, .. } in entries {
        match kind {
            JournalKind::Created { .. } => panic!("a run is created once"),
            JournalKind::Claimed {
                execution,
                lease_until,
                lost_leases,
            } => {
                r.status = Status::Running;
                r.execution = execution;
                r.lease_until = Some(lease_until);
                // The whole seconds from the record to the deadline, in the claim's range.
                let millis = lease_until
                    .as_millis()
                    .saturating_sub(at.as_millis())
                    .max(0);
                let seconds = u32::try_from(millis.saturating_add(999) / 1_000).unwrap_or(u32::MAX);
                r.lease_seconds = seconds.clamp(*LEASE_SECONDS.start(), *LEASE_SECONDS.end());
                r.claimed_by = Some(by);
                r.due_at = None;
                r.retry = None;
                if let Some(n) = lost_leases {
                    r.lost_leases = n;
                }
            }
            JournalKind::Released { due_at, .. } => {
                r.status = Status::Queued;
                r.due_at = Some(due_at);
                r.lease_until = None;
            }
            JournalKind::StepBegan { position, name, .. } => {
                r.steps = position;
                r.step = Some(name);
            }
            JournalKind::StepCompleted { .. } => {
                r.step = None;
                r.lost_leases = 0;
            }
            JournalKind::StepFailed {
                position,
                error,
                due_at,
                ..
            } => {
                r.error = Some(error);
                r.lost_leases = 0;
                match due_at {
                    // The step stays open for its retry.
                    Some(due_at) => queue(&mut r, due_at, RetryTarget::Step(position)),
                    None => r.step = None,
                }
            }
            JournalKind::BodyFailed { error, due_at, .. } => {
                r.error = Some(error);
                r.lost_leases = 0;
                r.body_failures += 1;
                queue(&mut r, due_at, RetryTarget::Body);
            }
            JournalKind::Completed { output, .. } => {
                r.status = Status::Completed;
                r.output = Some(output);
                r.ended_at = Some(at);
                r.lease_until = None;
            }
            JournalKind::Failed {
                error,
                lost_leases,
                body_failures,
                ..
            } => {
                let code = error.code.as_deref();
                match lost_leases {
                    Some(n) => r.lost_leases = n,
                    // An executor's report, through `FailRun`, resets the streak.
                    None if !code.is_some_and(|c| UNREPORTED.contains(&c)) => r.lost_leases = 0,
                    None => {}
                }
                r.body_failures = body_failures;
                r.status = Status::Failed;
                r.error = Some(error);
                r.ended_at = Some(at);
                r.lease_until = None;
            }
        }
    }
    r
}

fn queue(r: &mut Run, due_at: Timestamp, target: RetryTarget) {
    r.status = Status::Queued;
    r.due_at = Some(due_at);
    r.lease_until = None;
    r.retry = Some(target);
}
