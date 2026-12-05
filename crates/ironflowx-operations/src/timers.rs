//! Fire: the engine commits the deadlines that have passed, as the engine (T2, T3, T8).

use std::fmt;

use ironflowx_cell::{LedgerState, Submission, SubmitError};
use ironflowx_core::{SubmitAs, Timestamp};
use ironflowx_execution::{Command, FireLimit, Outcome};

use crate::{Engine, execution};

/// What one [`Engine::fire_due`] committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fired {
    /// The runs it failed by their run timeout, or whose step it failed by a step timeout, retried
    /// or for good: at most the limit.
    pub fired: u32,
    /// The earliest effective deadline still pending after the batch, or none.
    pub next_due: Option<Timestamp>,
}

/// Why [`Engine::fire_due`] has no outcome to report: `Draining` and `Unavailable` committed
/// nothing, and `Unknown` may have committed its batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireError {
    /// The engine drains: [`Engine::begin_drain`] has run.
    Draining,
    /// The ledger failed and refuses every call until it is reopened.
    Unavailable,
    /// The append's outcome is unknown: the batch may have committed, and the ledger is now
    /// unavailable until reopened, when a fire finds whatever is still due.
    Unknown,
}

impl fmt::Display for FireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Draining => "the engine is stopping",
            Self::Unavailable => "the ledger is unavailable until it is reopened",
            Self::Unknown => {
                "the fire's outcome is unknown: the ledger is unavailable until it is reopened"
            }
        })
    }
}

impl std::error::Error for FireError {}

impl Engine {
    /// Fails each run whose deadline has passed, and each step attempt whose effective deadline
    /// has, earliest first, then by run ID as text, at most `limit` runs, in one record attributed
    /// to the engine (`embedder:engine`). A run fails with `ironflowx.run_timed_out` alone, with
    /// its `ironflowx.run.failed` event, whether it is queued or an execution holds it; a step's
    /// attempt fails with `ironflowx.step_timed_out`, retried as a `FailStep` would be, and its
    /// execution is over, timed out. The rules pick them under the writer, by its time and the
    /// open time, so a call the ledger accepted first counts (T7). With nothing due, nothing is
    /// appended and `fired` is 0.
    ///
    /// Not an operation: no door, scope or CLI command reaches it, and it reads the engine's clock
    /// (T3).
    ///
    /// # Errors
    ///
    /// `Draining` once [`Engine::begin_drain`] has run, and `Unavailable` once the ledger has
    /// failed, either before it looks for anything due; `Unavailable` and `Unknown` as for any
    /// submission.
    pub async fn fire_due(&self, limit: FireLimit) -> Result<Fired, FireError> {
        if *self.drain.borrow() {
            return Err(FireError::Draining);
        }
        if self.ledger.state() == LedgerState::Unavailable {
            return Err(FireError::Unavailable);
        }
        let fire = Submission::Execution(Command::Fire { limit });
        match self.ledger.submit(fire, SubmitAs::engine()).await {
            Ok(committed) => match execution::outcome(committed.outcome) {
                Outcome::Fired { fired, next_due } => Ok(Fired { fired, next_due }),
                other => unreachable!("a fire answers Fired: {other:?}"),
            },
            Err(SubmitError::Unavailable) => Err(FireError::Unavailable),
            Err(SubmitError::Unknown) => Err(FireError::Unknown),
            Err(SubmitError::Refused(refusal)) => {
                unreachable!("no rule refuses a fire: {refusal:?}")
            }
        }
    }
}
