//! Fire: the engine commits the deadlines that have passed, as the engine (T2, T3, T8), and its
//! driver calls it on time (T12).

use std::fmt;
use std::time::Duration;

use ironflowx_cell::{Fault, LedgerState, Submission, SubmitError};
use ironflowx_core::{SubmitAs, Timestamp};
use ironflowx_execution::{Command, FireLimit, Outcome};

use crate::{Engine, RECHECK, changed_or_slept, execution, unless_drained};

/// What one [`Engine::fire_due`] committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fired {
    /// The runs it failed by their run timeout, or whose step it failed by a step timeout, retried
    /// or for good: at most the limit.
    pub fired: u32,
    /// The earliest effective deadline still pending after the batch, or none. Room is judged
    /// before the batch is applied, so it may name a deadline of a run whose last journal numbers
    /// this fire took, which no fire will take (D188).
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
    /// has, while the run's journal has room for that timeout (D188), earliest first, then by run
    /// ID as text, at most `limit` runs, in one record attributed to the engine
    /// (`embedder:engine`). A run fails with `ironflowx.run_timed_out` alone, with its
    /// `ironflowx.run.failed` event, whether it is queued or an execution holds it; a step's
    /// attempt fails with `ironflowx.step_timed_out`, retried as a `FailStep` would be, and its
    /// execution is over, timed out. The rules pick them under the writer, by its time and the open
    /// time, so a call the ledger accepted first counts (T7). With nothing due, nothing is appended
    /// and `fired` is 0.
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

    /// The timer driver: fires each deadline once it has passed, while its run's journal has room
    /// for that timeout (D188), with no request, until the engine drains (T12). It reads the next
    /// deadline and calls [`Engine::fire_due`] with the most a fire takes only when that deadline
    /// has passed at the event time the read judged it at, the later of the engine's clock and the
    /// last record's time, so a clock set back delays nothing already due. After a fire it reads
    /// again, and fires again if one is still due, as a full batch may leave one. Otherwise it
    /// sleeps until the first of that deadline, by the clock, a commit (which may set an earlier
    /// one), 5 seconds, or [`Engine::begin_drain`], then reads again. So with nothing due it
    /// submits nothing, and while it runs a timeout fires about as soon as it is due.
    ///
    /// Not an operation, and nothing starts it but its host: `ironflowx-host`'s `serve` spawns it
    /// beside its accept loop over the engine it shares, and joins it after the drain, before it
    /// closes the engine. An embedder that never runs it, nor calls `fire_due`, gets no timeouts;
    /// sleeps and retry delays still work, since a claim checks a due time itself.
    ///
    /// # Errors
    ///
    /// The ledger's [`Fault`] once it fails, as [`Engine::faulted`] would resolve, whether a read
    /// or a fire meets it, or the outcome of a fire is unknown. It ends then: the host closes the
    /// engine and opens it again.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime with its timer enabled.
    pub async fn drive_timers(&self) -> Result<(), Fault> {
        let mut drain = self.drain.subscribe();
        loop {
            // Taken before the read, so a commit after it wakes the wait below. A drain ends the
            // read or the wait, at once if one has begun, or a fire, which a drain refuses; a fire
            // submitted is awaited.
            let mut changes = self.ledger.changes();
            let Some(read) = unless_drained(&mut drain, self.ledger.next_deadline()).await else {
                return Ok(());
            };
            let (next, at) = read.map_err(|_| Fault)?;
            let now = self.clock.now();
            // Passed at the event time the read chose it by: grounds to fire. The writer decides,
            // at its own time, what is still due; a fire that finds nothing appends nothing.
            if next.is_some_and(|due| due <= at) {
                match self.fire_due(FireLimit::MAX).await {
                    // Read again: a full batch may leave a deadline passed.
                    Ok(_) => continue,
                    Err(FireError::Draining) => return Ok(()),
                    Err(FireError::Unavailable | FireError::Unknown) => return Err(Fault),
                }
            }
            // Behind the last record, event time stands still until the clock passes it, or a
            // commit, which wakes the wait, moves it: the distance is the clock's.
            let nap = next.map_or(RECHECK, |due| {
                let millis = due.as_millis().saturating_sub(now.as_millis());
                RECHECK.min(Duration::from_millis(u64::try_from(millis).unwrap_or(0)))
            });
            // A failed ledger wakes it too, and the next read meets the fault.
            if unless_drained(&mut drain, changed_or_slept(&mut changes, nap))
                .await
                .is_none()
            {
                return Ok(());
            }
        }
    }
}
