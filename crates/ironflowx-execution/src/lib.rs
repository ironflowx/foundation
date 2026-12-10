//! Ironflow X execution rules: what a function may be, who may work on a run, and what a step call
//! answers.
//!
//! [`decide`] checks a [`Command`] against the current state and returns what to append: entries,
//! and the engine's own events, which the ledger sequences with event rules; [`fold`] applies an
//! appended entry to the read store; [`trigger`] makes the runs an emit's new events create;
//! [`get_function`], [`list_functions`], [`get_run`] and [`list_runs`] read back, [`explain`]
//! says why a run is where it is, and
//! [`claim_pairs`] checks a
//! waiting claim before it reads. Nothing here does I/O, reads a
//! clock or draws randomness (LED-15): state comes through [`ExecutionView`], goes out through
//! [`ExecutionTables`], and IDs and jitter come from the caller's [`Draws`].

// Purity (LED-15): forbid, so an inner #[allow] cannot switch these off.
#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_methods, clippy::disallowed_types)]
#![forbid(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

mod codec;
mod explain;

#[cfg(feature = "__tables-contract")]
#[doc(hidden)]
pub mod contract;

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;

use ironflowx_core::limits::{
    MAX_DATA_BYTES, MAX_ERROR_CODE_BYTES, MAX_ERROR_MESSAGE_BYTES, MAX_FUNCTION_NAME_BYTES,
    MAX_STEP_INPUT_BYTES, MAX_STEP_NAME_BYTES, MAX_STEPS,
};
use ironflowx_core::{
    Emitter, EventId, IncarnationToken, Lease, RunId, SequencedTime, Timestamp, cursor,
};
/// The types this crate's API names from event rules, so a caller needs no `ironflowx-events`.
pub use ironflowx_events::{EngineEmit, Error, Event, NewEvent, PageBudget, Refusal};
use ironflowx_events::{EngineEvent, check_key, check_name, check_value, engine_event};

pub use codec::{decode, encode};
pub use explain::{Explanation, Next, QueuedBecause, Reason, explain};

/// The most triggers a function holds.
const MAX_TRIGGERS: usize = 10;
/// The most functions one event name triggers (D100).
const MAX_PER_EVENT: u64 = 20;
/// The most functions an environment holds.
const MAX_FUNCTIONS: u64 = 1_000;
const MAX_ATTEMPTS: RangeInclusive<u32> = 1..=100;
/// A function's attempts when its policy names none.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 10;
const FIRST_DELAY_SECONDS: RangeInclusive<u32> = 1..=3_600;
const MAX_DELAY_SECONDS: RangeInclusive<u32> = 1..=86_400;
/// A `sleep_seconds`: 1 second to 366 days; its end is also how far ahead a `sleep_until` may be,
/// which has no lower bound (T4).
const SLEEP_SECONDS: RangeInclusive<u32> = 1..=31_622_400;
/// A page of functions or runs: 20 when no limit is asked, at most 200.
const DEFAULT_PAGE: u32 = 20;
const MAX_PAGE: u32 = 200;
/// The most `name@code` pairs a claim names.
const MAX_PAIRS: usize = 100;
/// The longest lease a claim asks for, in seconds; so the longest an open delays a claim.
pub const MAX_LEASE_SECONDS: u32 = 900;
const LEASE_SECONDS: RangeInclusive<u32> = 10..=MAX_LEASE_SECONDS;
const DEFAULT_LEASE_SECONDS: u32 = 60;
const WAIT_SECONDS: RangeInclusive<u32> = 0..=20;

/// The most leases a heartbeat names.
const MAX_LEASES: usize = 100;
/// Lost leases in a row without progress that fail a run (D97).
const MAX_LOST_LEASES: u32 = 10;
/// The most runs one claim fails for their lost leases before it stops, empty.
const MAX_FAILED_BY_CLAIM: u32 = 100;
/// The journal numbers a caller's call leaves to the engine in a run that stays live (D188): room
/// for it to end through claims and fires alone. A step timeout's failure and release, then a
/// claim, one after each lost lease short of `MAX_LOST_LEASES`, and the failure of the last.
pub const ENGINE_RESERVE: u32 = MAX_LOST_LEASES + 3;
/// The engine's error code for a run that keeps losing its executor.
const EXECUTOR_LOST: &str = "ironflowx.executor_lost";
/// The engine's error code for code that asked for its steps in another order (D110).
const STEP_ORDER: &str = "ironflowx.step_order";
/// The engine's error code for a run past [`MAX_STEPS`].
const TOO_MANY_STEPS: &str = "ironflowx.too_many_steps";
/// The engine's error code for a `once` step an earlier execution began and left open (D93).
const UNKNOWN_OUTCOME: &str = "ironflowx.unknown_outcome";
/// The engine's error code for a run that outlived its run timeout (T6).
const RUN_TIMED_OUT: &str = "ironflowx.run_timed_out";
/// A run timeout's seconds, when one is put: 366 days at most. 0 means none, as absent does.
const RUN_TIMEOUT_SECONDS: RangeInclusive<u32> = 1..=31_622_400;
/// The engine's error code for an attempt of a step that outlived its step timeout (T5).
const STEP_TIMED_OUT: &str = "ironflowx.step_timed_out";
/// A step timeout's seconds, a function's default or a begin's: a day at most. 0 means none, as
/// absent does.
const STEP_TIMEOUT_SECONDS: RangeInclusive<u32> = 1..=86_400;
/// An absent run input, step output or run output: JSON `null`.
const NULL: &[u8] = b"null";

/// A function's definition, as put. The policy fields are `None` when not put: a default is
/// applied when the policy is used, never stored (D99).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub name: String,
    pub code: String,
    /// Exact event names, kept and listed in name order.
    pub triggers: Vec<String>,
    pub max_attempts: Option<u32>,
    pub first_delay_seconds: Option<u32>,
    pub max_delay_seconds: Option<u32>,
    /// How long a run of the function may live, from its creation: its deadline is fixed when it
    /// is made (T6). A put of 0 stores `None`, as one without it does.
    pub run_timeout_seconds: Option<u32>,
    /// How long one begin of a step may take, unless the begin asks for less: the lower one
    /// applies (T5). A put of 0 stores `None`, as one without it does.
    pub step_timeout_seconds: Option<u32>,
}

/// A stored function: its definition, with the time and attribution of the record that put it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    pub definition: Definition,
    pub put_at: Timestamp,
    pub put_by: Emitter,
}

/// A run's status. It changes only when a record commits (D105).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Queued,
    Running,
    Completed,
    Failed,
}

impl Status {
    /// Its name on the wire and in the read store.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    /// The status of a name [`Self::as_str`] gives.
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Queued, Self::Running, Self::Completed, Self::Failed]
            .into_iter()
            .find(|s| s.as_str() == name)
    }
}

/// What a run was created from: an event, or a direct start's input, JSON text. A run names its
/// event by ID (D101); a claim carries the event whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin<E = EventId> {
    Event(E),
    Input(Vec<u8>),
}

/// The source and first step a fork may perform again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForkSource {
    pub run_id: RunId,
    pub step: u32,
}

/// One contiguous range, ending at `through` inclusive, from the run that recorded its outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OriginRange {
    pub through: u32,
    pub origin: RunId,
}

/// A run, as the read store holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub id: RunId,
    pub forked_from: Option<ForkSource>,
    /// Creation order: a number per environment from 1.
    pub sequence: u64,
    pub function: String,
    /// The run's code label: the function's, or one a fork selected, when the run was created;
    /// changed only by a relabel (RUN-7).
    pub code: String,
    pub status: Status,
    pub origin: Origin,
    pub created_at: Timestamp,
    pub created_by: Emitter,
    /// While queued.
    pub due_at: Option<Timestamp>,
    /// The current execution's number; 0 before the first claim.
    pub execution: u32,
    /// While running.
    pub lease_until: Option<Timestamp>,
    /// The current execution's lease length, which a renewal adds to now; 0 before the first
    /// claim.
    pub lease_seconds: u32,
    /// Who the current execution's claim was attributed to: the fence compares it.
    pub claimed_by: Option<Emitter>,
    /// Leases lost in a row without progress: a claim of the run while it was running counts
    /// one. A recorded step outcome or an executor's failure report sets it back to 0.
    pub lost_leases: u32,
    /// Failures reported outside steps.
    pub body_failures: u32,
    /// While queued for a retry. A release queues a run without a retry target.
    pub retry: Option<RetryTarget>,
    /// How many steps have been begun in the run's life.
    pub steps: u32,
    /// The open step's name, if one is open.
    pub step: Option<String>,
    /// JSON text, once completed.
    pub output: Option<Vec<u8>>,
    /// The last error, once one is recorded.
    pub error: Option<RunError>,
    pub ended_at: Option<Timestamp>,
    /// A relabel ended the current execution: until the next claim, its `ReleaseRun` is
    /// `Conflict` (O14).
    pub relabelled: bool,
    /// When the run fails if it has not ended: its creation's time plus its function's run
    /// timeout then. Fixed once set (TMR-6).
    pub deadline: Option<Timestamp>,
    /// A step timeout ended the current execution: until the next claim, while the run stays
    /// queued, its calls are `Conflict`, never `retry` or `due_at`, but a report of a step
    /// recorded earlier, by any execution, which answers that step's outcome (T15).
    pub timed_out: bool,
    /// While running, the deadline of the open step its current execution began, if that begin
    /// set one. [`get_run`] reads it from the step: the tables neither keep nor fill it.
    pub step_deadline: Option<Timestamp>,
    /// The number of the run's last journal entry: every entry raises it, and nothing else does.
    /// [`get_run`] reads it from the journal: the tables neither keep nor fill it, and leave 0.
    pub journal_length: u32,
}

/// A run's error. A code that begins with `ironflowx.` is the engine's own (D111).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunError {
    pub code: Option<String>,
    pub message: String,
    /// The step it is about: of a step's failure, or of a step-order mismatch.
    pub step: Option<StepRef>,
}

/// The namespace reserved for engine errors (D111).
fn is_engine_code(code: &str) -> bool {
    code.starts_with("ironflowx.")
}

/// Whether a step failure with this code counts an attempt of its step: an executor's, and a step
/// timeout, which the engine writes as a `FailStep` would be (RUN-9); no other engine failure.
fn counts_attempt(code: Option<&str>) -> bool {
    code.is_none_or(|code| code == STEP_TIMED_OUT || !is_engine_code(code))
}

/// Whether a retry counts against the body or a step at the given position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryTarget {
    Body,
    /// Step positions start at 1.
    Step(u32),
}

/// A step, as an error names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRef {
    pub position: u32,
    pub name: String,
}

/// A step of a run, as its first begin recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// From 1; with the name, its identity.
    pub position: u32,
    pub name: String,
    pub once: bool,
    /// JSON text, if one was sent.
    pub input: Option<Vec<u8>>,
    /// The execution that began it.
    pub execution: u32,
    /// The number of failures reported for this step.
    pub failures: u32,
    /// Its recorded output, JSON text, if it completed.
    pub output: Option<Vec<u8>>,
    /// Its recorded failure, if it failed. A step with neither is open.
    pub error: Option<RunError>,
    /// A sleep's due time, set by its first begin; `None` for any other step.
    pub sleep_until: Option<Timestamp>,
    /// The deadline its latest begin set: that begin's time plus the step timeout that applied
    /// (T5). It counts only while the execution that began it holds the run, and an open step
    /// loses it when that execution ends, in any way (D178); the journal keeps the begin's.
    pub deadline: Option<Timestamp>,
}

impl Step {
    /// Whether it has a recorded outcome.
    pub const fn resolved(&self) -> bool {
        self.output.is_some() || self.error.is_some()
    }
}

/// What a client asks of execution rules. Text a rule must check (a lease, a `name@code` pair)
/// stays text here, so [`decide`] answers it in the fence's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    PutFunction(Definition),
    /// A run of `function`, with `input`, JSON text (`null` when `None`). A start with an
    /// idempotency key that started or forked a run of the same function answers that run.
    StartRun {
        function: String,
        input: Option<Vec<u8>>,
        idempotency_key: Option<String>,
    },
    /// Creates a new run carrying the source's recorded steps before `from_step`. Its key is a
    /// start key (D102): one that started or forked a run of the source's function answers
    /// that run.
    Fork {
        run_id: String,
        from_step: u32,
        code: Option<String>,
        idempotency_key: Option<String>,
    },
    /// Takes at most one due run of the pairs it names. It never waits (#226 adds the wait).
    Claim {
        functions: Vec<String>,
        lease_seconds: Option<u32>,
        wait_seconds: Option<u32>,
    },
    /// With `sleep_seconds` or `sleep_until`, the step is a sleep: begun new, it queues the run
    /// until the begin's time plus that many seconds, or until that time, and ends the execution;
    /// a time that has passed completes it at once (architecture.md, "Sleep"). `timeout_seconds`
    /// bounds this begin of a step that is not a sleep, with the function's default: the lower
    /// one applies, and 0 means none, as absent does.
    BeginStep {
        lease: String,
        position: u32,
        name: String,
        once: bool,
        input: Option<Vec<u8>>,
        sleep_seconds: Option<u32>,
        sleep_until: Option<Timestamp>,
        timeout_seconds: Option<u32>,
    },
    CompleteStep {
        lease: String,
        position: u32,
        output: Option<Vec<u8>>,
    },
    FailStep {
        lease: String,
        position: u32,
        code: Option<String>,
        message: String,
        final_failure: bool,
        retry_after_seconds: Option<u32>,
    },
    FailRun {
        lease: String,
        failed_step: Option<u32>,
        code: Option<String>,
        message: Option<String>,
        final_failure: Option<bool>,
        retry_after_seconds: Option<u32>,
    },
    /// `CompleteRun`.
    Complete {
        lease: String,
        steps: u32,
        output: Option<Vec<u8>>,
    },
    /// Renews each lease it names that is accepted, in one record; each answers on its own.
    Heartbeat {
        leases: Vec<String>,
    },
    /// `ReleaseRun`: the run is due now, and nothing is counted.
    Release {
        lease: String,
    },
    /// `RelabelRun`: the run, which has not ended, moves to the code label `code`. With
    /// `if_unheld`, a change of label is refused while an execution holds the run.
    Relabel {
        run: String,
        code: String,
        if_unheld: bool,
    },
    /// Times out, as the engine, each run whose deadline has passed by the writer's time, and
    /// each step whose effective deadline has, at most `limit` of them, earliest first ([`due`]).
    /// Only the engine submits it (T3, T8).
    Fire {
        limit: FireLimit,
    },
}

/// How many runs one fire may time out: 1 to [`FireLimit::MAX`] (T10). It holds no more, so a
/// fire's record stays bounded: [`FireLimit::new`] answers `None` outside that range, and its field
/// is private.
///
/// ```
/// use ironflowx_execution::FireLimit;
/// assert_eq!(FireLimit::new(0), None);
/// assert_eq!(FireLimit::new(1).map(FireLimit::get), Some(1));
/// assert_eq!(FireLimit::new(500), Some(FireLimit::MAX));
/// assert_eq!(FireLimit::new(501), None);
/// ```
///
/// ```compile_fail,E0603
/// let _ = ironflowx_execution::FireLimit(501);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FireLimit(u16);

impl FireLimit {
    pub const MAX: Self = Self(500);

    /// `None` for 0 or over [`Self::MAX`].
    pub const fn new(limit: u16) -> Option<Self> {
        if limit >= 1 && limit <= Self::MAX.0 {
            Some(Self(limit))
        } else {
            None
        }
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

/// A timeout whose effective deadline has passed, as [`due`] names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// The run's deadline, its effective deadline (T9).
    Run { run: RunId, deadline: Timestamp },
    /// The open step's deadline, with its effective deadline ([`step_due_at`]).
    Step {
        run: RunId,
        position: u32,
        effective: Timestamp,
    },
}

impl Due {
    /// Its effective deadline, and its run's ID as text: [`due`]'s order.
    fn order(&self) -> (Timestamp, String) {
        match *self {
            Self::Run { run, deadline } => (deadline, run.to_string()),
            Self::Step { run, effective, .. } => (effective, run.to_string()),
        }
    }
}

/// One entry of a record. It carries every value [`decide`] computed. [`fold`] derives table
/// values from the entry and its record using fixed rules. Retry policy is read during
/// [`decide`]. Time and attribution come from the record. Of the run entries, only creation, fork
/// and relabel carry code labels (RUN-7); `FunctionPut` carries the function's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    FunctionPut(Definition),
    RunForked(RunForked),
    /// Queued, due at once.
    RunCreated {
        run: RunId,
        sequence: u64,
        function: String,
        code: String,
        origin: Origin,
    },
    /// The run is running under `execution` until `lease_until`, held by the record's
    /// attribution; the lease's length is the deadline less the record's time.
    Claimed {
        run: RunId,
        execution: u32,
        lease_until: Timestamp,
    },
    /// The current execution's lease runs until `lease_until`.
    LeaseRenewed {
        run: RunId,
        lease_until: Timestamp,
    },
    /// A claim took the run while it was running: it has lost `lost_leases` in a row.
    LeaseLost {
        run: RunId,
        lost_leases: u32,
    },
    /// The run is queued, due at the record's time; nothing is counted.
    Released {
        run: RunId,
    },
    StepBegan {
        run: RunId,
        position: u32,
        name: String,
        once: bool,
        input: Option<Vec<u8>>,
        execution: u32,
    },
    StepCompleted {
        run: RunId,
        position: u32,
        output: Vec<u8>,
    },
    /// The companion of the `StepBegan` before it in its record: the step is a sleep, and the run
    /// is queued, due at `due_at`, with no lease. Its execution is over, and nothing is counted.
    SleepScheduled {
        run: RunId,
        position: u32,
        due_at: Timestamp,
    },
    /// The step's final failure, its recorded outcome.
    StepFailed {
        run: RunId,
        position: u32,
        error: RunError,
    },
    /// A failure that ended the execution and left the step or body open for another try.
    RetryScheduled {
        run: RunId,
        error: RunError,
        due_at: Timestamp,
    },
    /// Resets lost leases and counts a body failure when applicable, before `RunFailed`.
    TerminalFailureReported {
        run: RunId,
        body: bool,
    },
    RunCompleted(RunCompleted),
    RunFailed(RunFailed),
    /// A start's or a fork's idempotency key names `run`, which the same record created or
    /// forked, for as long as the run lasts. Start keys are a space of their own, beside events'
    /// keys, shared by starts and forks (D102).
    StartKey {
        key: String,
        run: RunId,
    },
    /// The run moved from the code label `from` to `to` and has lost no lease in a row. `ended`:
    /// it was running, and its execution is over, queued due at the record's time with nothing
    /// counted.
    RunRelabelled {
        run: RunId,
        from: String,
        to: String,
        ended: bool,
    },
    /// The companion of the `FunctionPut` before it in its record: the function's timeouts,
    /// either or both.
    FunctionTimeouts {
        function: String,
        step: Option<u32>,
        run: Option<u32>,
    },
    /// The companion of the `RunCreated` or `RunForked` before it in its record: the run's deadline
    /// (T6, D177).
    RunDeadline {
        run: RunId,
        deadline: Timestamp,
    },
    /// The companion of the `StepBegan` before it in its record: that begin's deadline (T5).
    StepDeadline {
        run: RunId,
        position: u32,
        deadline: Timestamp,
    },
}

/// The new run and the origin of each carried position, as decided before append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunForked {
    pub run: RunId,
    pub sequence: u64,
    pub function: String,
    pub code: String,
    pub source: ForkSource,
    pub origins: Vec<OriginRange>,
}

/// A run's completion. Only [`decide`] makes one, in the [`Decision`] that holds its end event
/// (RUN-2): its fields are private, and what [`decode`] reads back is a [`Stored`], from which no
/// entry comes out.
///
/// ```compile_fail,E0451
/// let _ = ironflowx_execution::RunCompleted { run: todo!(), output: Vec::new() };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCompleted {
    run: RunId,
    output: Vec<u8>,
}

impl RunCompleted {
    pub const fn run(&self) -> RunId {
        self.run
    }

    /// JSON text.
    pub fn output(&self) -> &[u8] {
        &self.output
    }
}

/// A run's failure. Only [`decide`] makes one, in the [`Decision`] that holds its end event
/// (RUN-2), as [`RunCompleted`].
///
/// ```compile_fail,E0451
/// let _ = ironflowx_execution::RunFailed { run: todo!(), error: todo!() };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFailed {
    run: RunId,
    error: RunError,
}

impl RunFailed {
    pub const fn run(&self) -> RunId {
        self.run
    }

    pub const fn error(&self) -> &RunError {
        &self.error
    }
}

/// An entry as a record holds it: what [`encode`] writes, [`decode`] reads and [`fold`] applies.
/// An [`Entry`] becomes one; nothing turns one back into an entry, so a decoded `RunCompleted`
/// joins no decision (RUN-2). `encode` takes any `Stored`: only the ledger's writer appends what it
/// encodes, and only what `decide` decided.
///
/// ```compile_fail,E0616
/// fn out(s: ironflowx_execution::Stored) -> ironflowx_execution::Entry { s.0 }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored(Entry);

impl From<Entry> for Stored {
    fn from(entry: Entry) -> Self {
        Self(entry)
    }
}

/// So a reader of records can say which entry it holds.
impl PartialEq<Entry> for Stored {
    fn eq(&self, entry: &Entry) -> bool {
        self.0 == *entry
    }
}

/// A journal entry as the read store keeps it: what [`fold`] works out from an entry and its
/// record (D137). Inputs and outputs stay in the step and run rows it points at (O1). The
/// execution an entry belongs to and a failure's attempt follow from the entries before it, so
/// [`get_run_journal`] works them out as it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    ForkTo {
        run: RunId,
        step: u32,
    },
    ForkFrom {
        code: String,
        source: crate::ForkSource,
    },
    Carried {
        position: u32,
        origin: RunId,
    },
    Created {
        function: String,
        code: String,
    },
    /// `lost_leases` when the claim took a running run.
    Claimed {
        execution: u32,
        lease_until: Timestamp,
        lost_leases: Option<u32>,
    },
    /// Due at the entry's time.
    Released,
    /// A sleep's release: due at `due_at`.
    Slept {
        due_at: Timestamp,
    },
    /// `deadline`: the one this begin set, if any.
    StepBegan {
        position: u32,
        deadline: Option<Timestamp>,
    },
    StepCompleted {
        position: u32,
    },
    /// `due_at` when it is retried; final without one.
    StepFailed {
        position: u32,
        error: RunError,
        due_at: Option<Timestamp>,
    },
    BodyFailed {
        error: RunError,
        due_at: Timestamp,
    },
    /// The run's code label changed from `from` to `to`; `ended`: the run was running, and the
    /// relabel ended its execution.
    Relabelled {
        from: String,
        to: String,
        ended: bool,
    },
    Completed,
    /// `lost_leases` when the tenth lost lease ended it.
    Failed {
        error: RunError,
        lost_leases: Option<u32>,
    },
}

impl Recorded {
    /// The step it is about, if any: `position` reads these (O3). A body failure names no step,
    /// and a fork's entries name the source's step, not one of this run's.
    pub const fn position(&self) -> Option<u32> {
        match self {
            Self::StepBegan { position, .. }
            | Self::StepCompleted { position }
            | Self::StepFailed { position, .. }
            | Self::Carried { position, .. } => Some(*position),
            Self::ForkTo { .. }
            | Self::ForkFrom { .. }
            | Self::Relabelled { .. }
            | Self::Created { .. }
            | Self::Claimed { .. }
            | Self::Released
            | Self::Slept { .. }
            | Self::BodyFailed { .. }
            | Self::Completed
            | Self::Failed { .. } => None,
        }
    }
}

/// A stored journal entry: its number in its run, from 1, and its record's time and attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRow {
    pub number: u32,
    pub at: Timestamp,
    pub by: Emitter,
    pub recorded: Recorded,
}

/// One line of a run's journal, as [`get_run_journal`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// From 1 in its run, dense.
    pub number: u32,
    /// The event-clock time of its record.
    pub at: Timestamp,
    /// Who made its record.
    pub by: Emitter,
    pub kind: JournalKind,
}

impl JournalEntry {
    /// What a journal page's 3 MiB counts of it, in bytes: its input (`created`, `forked`,
    /// `step_began`), its output (`step_completed`, `completed`), its error's code and message
    /// (each failure), or a carried step's input, output and error.
    pub fn payload_bytes(&self) -> usize {
        let error = |e: &RunError| e.code.as_ref().map_or(0, String::len) + e.message.len();
        match &self.kind {
            JournalKind::Carried {
                input,
                output,
                error: e,
                ..
            } => {
                input.as_ref().map_or(0, Vec::len)
                    + output.as_ref().map_or(0, Vec::len)
                    + e.as_ref().map_or(0, error)
            }
            JournalKind::Created { origin, .. } | JournalKind::ForkFrom { origin, .. } => {
                match origin {
                    Origin::Input(input) => input.len(),
                    Origin::Event(_) => 0,
                }
            }
            JournalKind::StepBegan { input, .. } => input.as_ref().map_or(0, Vec::len),
            JournalKind::StepCompleted { output, .. } | JournalKind::Completed { output, .. } => {
                output.len()
            }
            JournalKind::StepFailed { error: e, .. }
            | JournalKind::BodyFailed { error: e, .. }
            | JournalKind::Failed { error: e, .. } => error(e),
            JournalKind::ForkTo { .. }
            | JournalKind::Relabelled { .. }
            | JournalKind::Claimed { .. }
            | JournalKind::Released { .. } => 0,
        }
    }
}

/// One page of a run's journal, oldest first. `next` continues after its last entry; `None` on
/// the last page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalPage {
    pub entries: Vec<JournalEntry>,
    pub next: Option<String>,
}

/// What a run's journal rows up to a number say of the rows after it, which
/// [`get_run_journal`] works an entry's execution and attempt out from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JournalBefore {
    /// The execution of the latest claim; 0 before any.
    pub execution: u32,
    /// How many body failures there were.
    pub body_failures: u32,
    /// Each step asked about: its failures with each error code, as `(position, code, count)`.
    pub step_failures: Vec<(u32, Option<String>, u32)>,
}

/// What a journal entry says happened, with that kind's fields (architecture.md, "The journal").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalKind {
    ForkTo {
        run: RunId,
        step: u32,
    },
    /// The fork's side, with the fresh deadline its function's run timeout gave it (T6).
    ForkFrom {
        function: String,
        code: String,
        origin: Origin,
        source: crate::ForkSource,
        deadline: Option<Timestamp>,
    },
    Carried {
        position: u32,
        name: String,
        once: bool,
        input: Option<Vec<u8>>,
        output: Option<Vec<u8>>,
        error: Option<RunError>,
        origin: RunId,
    },
    /// An event or a direct start created the run, with its deadline if its function had a run
    /// timeout.
    Created {
        function: String,
        code: String,
        origin: Origin,
        deadline: Option<Timestamp>,
    },
    /// A claim took the run; `lost_leases` when it took a running run.
    Claimed {
        execution: u32,
        lease_until: Timestamp,
        lost_leases: Option<u32>,
    },
    /// The executor gave the run back, or a sleep queued it until `due_at`.
    Released {
        execution: u32,
        due_at: Timestamp,
    },
    /// A step was begun, for the first time or again by a later execution. `sleep_until`: the
    /// step is a sleep, due then. `deadline`: the one this begin set, if any.
    StepBegan {
        execution: u32,
        position: u32,
        name: String,
        once: bool,
        input: Option<Vec<u8>>,
        sleep_until: Option<Timestamp>,
        deadline: Option<Timestamp>,
    },
    StepCompleted {
        execution: u32,
        position: u32,
        output: Vec<u8>,
    },
    /// A step's failure: retried at `due_at`, or final without one.
    StepFailed {
        execution: u32,
        position: u32,
        error: RunError,
        attempt: u32,
        due_at: Option<Timestamp>,
    },
    /// A failure outside any step, retried at `due_at`.
    BodyFailed {
        execution: u32,
        error: RunError,
        attempt: u32,
        due_at: Timestamp,
    },
    /// The run's code label changed from `from` to `to`; `execution`: the one the relabel ended,
    /// when the run was running.
    Relabelled {
        from: String,
        to: String,
        execution: Option<u32>,
    },
    Completed {
        execution: u32,
        output: Vec<u8>,
    },
    /// The run ended with an error; `lost_leases` when the tenth lost lease ended it.
    /// `body_failures`: the run's failures outside any step, as it ended, the terminal report's
    /// included when it counted.
    Failed {
        execution: u32,
        error: RunError,
        lost_leases: Option<u32>,
        body_failures: u32,
    },
}

/// What a claim answers when it took a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub lease: Lease,
    pub function: String,
    pub code: String,
    /// The run's event, whole, or its input.
    pub origin: Origin<Event>,
    pub lease_until: Timestamp,
    /// A third of the lease's length.
    pub renew_after_seconds: u32,
}

/// A run that has ended, as an answer names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEnd {
    pub run: RunId,
    pub status: Status,
    /// The run's last error, as [`get_run`] reads it: a failed run's, or a handled step failure's.
    pub error: Option<RunError>,
}

/// What `BeginStep` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begun {
    /// Do the work; by `timeout_at`, when this begin has a deadline.
    Run {
        attempt: u32,
        timeout_at: Option<Timestamp>,
    },
    /// The step's recorded output, byte for byte.
    Completed { output: Vec<u8> },
    /// The step's recorded failure.
    Failed { error: RunError },
    /// The run has ended.
    Ended(RunEnd),
    /// The step is a sleep: the run is queued until `due_at` and this execution is over.
    Sleeping { due_at: Timestamp },
}

/// What a command answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    FunctionPut {
        function: Function,
        changed: bool,
    },
    RunStarted {
        run: RunId,
        duplicate: bool,
    },
    /// `None`: nothing was due.
    Claimed(Option<Claim>),
    StepBegun(Begun),
    /// The step's recorded output: this call's, or the first one's.
    StepCompleted {
        output: Vec<u8>,
    },
    /// The step's recorded failure, which came first.
    StepFailed {
        error: RunError,
    },
    RunEnded(RunEnd),
    Retried {
        due_at: Timestamp,
    },
    /// `Heartbeat`: one per lease, in input order; the new deadline, or why it was refused.
    Renewed(Vec<Result<Timestamp, Refusal>>),
    /// `ReleaseRun`: when the run is due.
    Released {
        due_at: Timestamp,
    },
    /// `RelabelRun`: the run as it is after, and whether the relabel changed it.
    Relabelled {
        run: Run,
        changed: bool,
    },
    /// `Command::Fire`: how many timeouts it fired, a run's failure by its run timeout or a step's
    /// attempt failed by its step timeout, and the earliest deadline still pending after them,
    /// passed or not. Room is judged before the batch is applied, so `next_due` may name a
    /// deadline of a run whose last journal numbers this fire took, which no fire will take (D188).
    Fired {
        fired: u32,
        next_due: Option<Timestamp>,
    },
}

/// What [`decide`] returns. Its parts come out together, so the entries and the engine events that
/// belong with them reach the ledger as one (RUN-2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    outcome: Outcome,
    entries: Vec<Entry>,
    engine_events: Vec<EngineEmit>,
}

impl Decision {
    /// The answer, the entries to append and the engine's events to sequence into the same record.
    /// Nothing is to be appended when both lists are empty.
    pub fn into_parts(self) -> (Outcome, Vec<Entry>, Vec<EngineEmit>) {
        (self.outcome, self.entries, self.engine_events)
    }
}

/// What [`decide`] may draw: one ID per run created and one fraction per retry scheduled.
pub struct Draws<'a> {
    pub run_ids: &'a mut dyn Iterator<Item = RunId>,
    pub retry_jitter: &'a mut dyn Iterator<Item = u16>,
}

/// The current state, as `decide` and the queries read it.
pub trait ExecutionView {
    type Error;
    fn function(&self, name: &str) -> Result<Option<Function>, Self::Error>;
    /// How many functions but `other_than` have `event` among their triggers.
    fn triggered_by(&self, event: &str, other_than: &str) -> Result<u64, Self::Error>;
    /// How many functions there are.
    fn function_count(&self) -> Result<u64, Self::Error>;
    /// Up to `limit` functions, in name order, each named after `after`, or from the first when
    /// `None`.
    fn functions_after(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Function>, Self::Error>;
    fn run(&self, id: RunId) -> Result<Option<Run>, Self::Error>;
    /// First recording run of a counted position, or None if its step is still open.
    fn recorded_origin(&self, run: RunId, position: u32) -> Result<Option<RunId>, Self::Error>;
    /// The run an idempotency key names, and its function, whether a start or a fork wrote the key
    /// (D102, D160): a store that holds the key but lacks its run has failed.
    fn started(&self, key: &str) -> Result<Option<(RunId, String)>, Self::Error>;
    /// Up to `limit` runs, newest first, each with a sequence below `before`, or from the newest
    /// when `None`, that match each filter that is `Some`.
    fn runs_before(
        &self,
        function: Option<&str>,
        code: Option<&str>,
        status: Option<Status>,
        event: Option<EventId>,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, Self::Error>;
    /// A step the run counts among those begun: a store that lacks it has failed.
    fn step(&self, run: RunId, position: u32) -> Result<Step, Self::Error>;
    /// Each function with `event` among its triggers, in name order.
    fn triggered(&self, event: &str) -> Result<Vec<Triggered>, Self::Error>;
    /// The event a run names: a store that lacks it has failed.
    fn run_event(&self, id: EventId) -> Result<Event, Self::Error>;
    /// The highest run sequence; 0 when there is no run.
    fn last_run_sequence(&self) -> Result<u64, Self::Error>;
    /// The run a claim of `pairs` takes at `now`, past the first `skip` of them: of one of those
    /// `(name, code)` pairs, queued and due by `now`, or running with a lease whose deadline, and
    /// `opened` plus its length, are both by `now`; the earliest due first, a lapsed lease due at
    /// the later of those two, then the first created. `opened` is the event time of the ledger's
    /// open (Opening).
    fn claimable(
        &self,
        pairs: &[(String, String)],
        now: Timestamp,
        opened: Timestamp,
        skip: u32,
    ) -> Result<Option<Run>, Self::Error>;
    /// The run's journal rows numbered above `after`, in number order; with `position`, that
    /// step's rows, each after the latest claim before it not yet read, whose execution it takes,
    /// and no other claim. Ask `budget` about
    /// each row but a claim read for a position, with the bytes of its input, output or error as
    /// [`JournalEntry::payload_bytes`] counts them, before reading it, and stop at the first it
    /// refuses: so a store never reads the row that ends a page. Rows it would
    /// read whose run is gone are a store that lost its row: an error.
    fn journal_rows(
        &self,
        run: RunId,
        position: Option<u32>,
        after: u32,
        budget: &mut PageBudget,
    ) -> Result<Vec<JournalRow>, Self::Error>;
    /// How many runs of `function` on `code` an execution holds at `now`: running, with a lease a
    /// claim may not take yet ([`lapses_at`] after `now`, for a ledger opened at `opened`).
    fn held(
        &self,
        function: &str,
        code: &str,
        now: Timestamp,
        opened: Timestamp,
    ) -> Result<u64, Self::Error>;
    /// The latest entry of the run's journal that left it queued: `created`, a fork's
    /// `fork_from`, `released`, `relabelled`, `body_failed`, or a `step_failed` with a due time.
    /// A run that has none has a lost journal, and the store has failed.
    fn queued_because(&self, run: RunId) -> Result<QueuedBecause, Self::Error>;
    /// The number of the run's last journal entry. A run that has none has a lost journal, and
    /// the store has failed.
    fn journal_length(&self, run: RunId) -> Result<u32, Self::Error>;
    /// What the run's journal rows numbered `through` and below say: the latest claim's
    /// execution, the body failures, and the failures of each step at `positions`, by code.
    fn journal_before(
        &self,
        run: RunId,
        through: u32,
        positions: &[u32],
    ) -> Result<JournalBefore, Self::Error>;
    /// Up to `limit` runs that have a deadline and have not ended, each with its deadline, the
    /// earliest first, then by run ID as text: passed or not.
    fn deadlines(&self, limit: u32) -> Result<Vec<(RunId, Timestamp)>, Self::Error>;
    /// Up to `limit` step deadlines that count, passed or not, each with its run, its position
    /// and its effective deadline ([`step_due_at`] for a ledger opened at `opened`), the earliest
    /// effective first, then by run ID as text. One counts when its run is running, and its step
    /// is the run's last, open, and begun by the current execution. Left out: a run whose own
    /// deadline is at or before `now`, which its run timeout fails alone.
    fn step_deadlines(
        &self,
        now: Timestamp,
        opened: Timestamp,
        limit: u32,
    ) -> Result<Vec<(RunId, u32, Timestamp)>, Self::Error>;
}

/// The read store, as `fold` writes it.
pub trait ExecutionTables {
    type Error;
    /// Inserts the function, or replaces the one of its name.
    fn put_function(&mut self, function: &Function) -> Result<(), Self::Error>;
    fn create_run(&mut self, run: &Run) -> Result<(), Self::Error>;
    /// Inserts a fresh queued run using the source row's input or event ID.
    fn create_fork(
        &mut self,
        fork: &RunForked,
        time: Timestamp,
        by: &Emitter,
    ) -> Result<(), Self::Error>;
    /// Stores a reference to a recorded step without moving its outcome.
    fn carry_step(&mut self, run: RunId, position: u32, origin: RunId) -> Result<(), Self::Error>;
    /// The run is running under `execution` until `lease_until`, a lease of `lease_seconds`, held
    /// by `by`; no relabel ended its execution.
    fn claim(
        &mut self,
        run: RunId,
        execution: u32,
        lease_until: Timestamp,
        lease_seconds: u32,
        by: &Emitter,
    ) -> Result<(), Self::Error>;
    /// The running run's lease runs until `lease_until`.
    fn renew(&mut self, run: RunId, lease_until: Timestamp) -> Result<(), Self::Error>;
    /// The run has lost `lost_leases` in a row.
    fn lose_lease(&mut self, run: RunId, lost_leases: u32) -> Result<(), Self::Error>;
    /// The running run is queued, due `at`, with no lease deadline.
    fn release(&mut self, run: RunId, at: Timestamp) -> Result<(), Self::Error>;
    /// The running run's step at `position`, which must be open and not a sleep yet, sleeps until
    /// `due_at`, and the run is queued, due then, with no lease deadline.
    fn sleep(&mut self, run: RunId, position: u32, due_at: Timestamp) -> Result<(), Self::Error>;
    /// Records the step, open, and counts it among the run's steps; or, for a step the run
    /// counts, which must be open, records the execution that began it again, with no deadline
    /// until its companion sets one, and keeps the rest.
    fn begin_step(&mut self, run: RunId, step: &Step) -> Result<(), Self::Error>;
    /// Records the step's output; no step is open after it, and the run has lost no lease in a
    /// row. A step with an outcome is the store's error (RUN-3).
    fn complete_step(
        &mut self,
        run: RunId,
        position: u32,
        output: &[u8],
    ) -> Result<(), Self::Error>;
    /// Records the step's final failure, which is also the run's last error; no step is open
    /// after it, and the run has lost no lease in a row. A step with an outcome is the store's
    /// error (RUN-3). Adds one to the step's failures when `counts` is true.
    fn fail_step(
        &mut self,
        run: RunId,
        position: u32,
        error: &RunError,
        counts: bool,
    ) -> Result<(), Self::Error>;
    /// Records a reported failure, counts it against `target`, and queues the run for its
    /// absolute due time with that target. A step target must be open.
    fn retry(
        &mut self,
        run: RunId,
        error: &RunError,
        due_at: Timestamp,
        target: RetryTarget,
    ) -> Result<(), Self::Error>;
    /// Resets consecutive lost leases; counts one failure for a body report.
    fn terminal_failure_reported(&mut self, run: RunId, body: bool) -> Result<(), Self::Error>;
    /// The run is completed with `output`, ended `at`.
    fn complete_run(&mut self, run: RunId, output: &[u8], at: Timestamp)
    -> Result<(), Self::Error>;
    /// The run, queued or running, is failed with `error`, ended `at`, with no due time, retry or
    /// lease deadline; its open step, if any, has no deadline.
    fn fail_run(&mut self, run: RunId, error: &RunError, at: Timestamp) -> Result<(), Self::Error>;
    /// The start key `key` names `run`. A key already taken is a store that has failed.
    fn start_key(&mut self, key: &str, run: RunId) -> Result<(), Self::Error>;
    /// The run is on the code label `code` and has lost no lease in a row. With `ended`, its
    /// running execution is over, ended by a relabel ([`Run::relabelled`]): the run is queued, due
    /// then, with no lease deadline. A run that does not exist is the store's error.
    fn relabel(
        &mut self,
        run: RunId,
        code: &str,
        ended: Option<Timestamp>,
    ) -> Result<(), Self::Error>;
    /// The function, which must exist, has a run timeout of `seconds`.
    fn set_run_timeout(&mut self, function: &str, seconds: u32) -> Result<(), Self::Error>;
    /// The function, which must exist, has a step timeout of `seconds`.
    fn set_step_timeout(&mut self, function: &str, seconds: u32) -> Result<(), Self::Error>;
    /// The running run's step at `position`, which must be its last, open, begun by its current
    /// execution and have no deadline yet, has the deadline `deadline`.
    fn set_step_deadline(
        &mut self,
        run: RunId,
        position: u32,
        deadline: Timestamp,
    ) -> Result<(), Self::Error>;
    /// The queued run's execution timed out ([`Run::timed_out`]), until the next claim.
    fn time_out(&mut self, run: RunId) -> Result<(), Self::Error>;
    /// The run, which must exist, be queued and have none, has the deadline `deadline` (TMR-6).
    fn set_deadline(&mut self, run: RunId, deadline: Timestamp) -> Result<(), Self::Error>;
    /// Appends `entry` to the run's journal, numbered one past the run's last entry, from 1.
    fn journal(
        &mut self,
        run: RunId,
        at: Timestamp,
        by: &Emitter,
        entry: &Recorded,
    ) -> Result<(), Self::Error>;
}

fn refused<E>(r: Refusal) -> Error<E> {
    Error::Refused(r)
}

fn invalid<E>(message: impl Into<String>) -> Error<E> {
    refused(Refusal::invalid(message))
}

/// Decides a command against the current state. `by` is the attribution its record will carry,
/// which the fence compares; `now` is the event-clock reading that stamps it; `opened` is the event
/// time of the ledger's open, which only a claim of a running run reads (RUN-18).
///
/// # Errors
///
/// A refusal, or the view's error.
///
/// # Panics
///
/// If `draws` runs out, or the view lacks a run it lists among the deadlines.
pub fn decide<V: ExecutionView>(
    view: &V,
    cmd: &Command,
    by: &Emitter,
    now: SequencedTime,
    opened: SequencedTime,
    draws: Draws<'_>,
) -> Result<Decision, Error<V::Error>> {
    let now = now.timestamp();
    let decision = match cmd {
        Command::PutFunction(definition) => put_function(view, definition, now, by),
        Command::StartRun {
            function,
            input,
            idempotency_key,
        } => start_run(
            view,
            function,
            input.as_deref(),
            idempotency_key.as_deref(),
            now,
            draws,
        ),
        Command::Fork {
            run_id,
            from_step,
            code,
            idempotency_key,
        } => fork_run(
            view,
            run_id,
            *from_step,
            code.as_deref(),
            idempotency_key.as_deref(),
            now,
            draws,
        ),
        Command::Claim {
            functions,
            lease_seconds,
            wait_seconds,
        } => {
            let (pairs, lease_seconds) = check_claim(functions, *lease_seconds, *wait_seconds)?;
            claim(view, &pairs, lease_seconds, now, opened.timestamp())
        }
        Command::BeginStep {
            lease,
            position,
            name,
            once,
            input,
            sleep_seconds,
            sleep_until,
            timeout_seconds,
        } => {
            if *position == 0 {
                return Err(invalid("a step position is from 1"));
            }
            let named = (1..=MAX_STEP_NAME_BYTES).contains(&name.len())
                && !name.chars().any(char::is_control);
            if !named {
                return Err(invalid(format!(
                    "a step name is 1 to {MAX_STEP_NAME_BYTES} bytes with no control character"
                )));
            }
            // A sleep refuses a timeout sent at all, 0 or out of range too, before its range.
            let fields = StepFields {
                once: *once,
                input: input.is_some(),
                timeout: timeout_seconds.is_some(),
            };
            let sleep = sleep_due(*sleep_seconds, *sleep_until, fields, now)?;
            let timeout_seconds = step_timeout("timeout_seconds", *timeout_seconds)?;
            if let Some(input) = input {
                check_value("step input", input, MAX_STEP_INPUT_BYTES).map_err(refused)?;
            }
            let run = fence(view, lease, by)?;
            let step = Begin {
                position: *position,
                name,
                once: *once,
                input: input.as_deref(),
                sleep,
                timeout_seconds,
            };
            begin_step(view, &run, &step, now)
        }
        Command::CompleteStep {
            lease,
            position,
            output,
        } => {
            if *position == 0 {
                return Err(invalid("a step position is from 1"));
            }
            let output = output.as_deref().unwrap_or(NULL);
            check_value("step output", output, MAX_DATA_BYTES).map_err(refused)?;
            let run = fence(view, lease, by)?;
            complete_step(view, &run, *position, output, now)
        }
        Command::FailStep {
            lease,
            position,
            code,
            message,
            final_failure,
            retry_after_seconds,
        } => {
            if *position == 0 {
                return Err(invalid("a step position is from 1"));
            }
            let failure = Failure::checked(
                code.as_deref(),
                message,
                *final_failure,
                *retry_after_seconds,
            )?;
            let run = fence(view, lease, by)?;
            report_step(view, &run, *position, failure, now, draws)
        }
        Command::FailRun {
            lease,
            failed_step,
            code,
            message,
            final_failure,
            retry_after_seconds,
        } => {
            let failure = match (failed_step, message) {
                (Some(position), None)
                    if code.is_none()
                        && final_failure.is_none()
                        && retry_after_seconds.is_none() =>
                {
                    if *position == 0 {
                        return Err(invalid("a step position is from 1"));
                    }
                    RunFailure::Step(*position)
                }
                (Some(_), _) => {
                    return Err(invalid(
                        "failed_step cannot be sent with code, message, final or retry_after_seconds",
                    ));
                }
                (None, Some(message)) => RunFailure::Body(Failure::checked(
                    code.as_deref(),
                    message,
                    final_failure.unwrap_or(false),
                    *retry_after_seconds,
                )?),
                (None, None) => return Err(invalid("fail run needs failed_step or message")),
            };
            let run = fence(view, lease, by)?;
            report_run(view, &run, failure, now, draws)
        }
        Command::Complete {
            lease,
            steps,
            output,
        } => {
            let output = output.as_deref().unwrap_or(NULL);
            check_value("run output", output, MAX_DATA_BYTES).map_err(refused)?;
            let run = fence(view, lease, by)?;
            complete(view, &run, *steps, output)
        }
        Command::Heartbeat { leases } => heartbeat(view, leases, by, now),
        Command::Release { lease } => {
            let fenced = fence(view, lease, by)?;
            let run = fenced.run();
            match run.status {
                Status::Running => {
                    let entry = Entry::Released { run: run.id };
                    answer(Outcome::Released { due_at: now }, vec![entry])
                }
                // A relabel or a step timeout ended it: its release must not read as success
                // (O14, T15).
                Status::Queued if run.retry.is_none() && !run.relabelled && !run.timed_out => {
                    let due_at = run.due_at.expect("a queued run is due");
                    answer(Outcome::Released { due_at }, Vec::new())
                }
                Status::Queued | Status::Completed | Status::Failed => Err(over(run)),
            }
        }
        Command::Relabel {
            run,
            code,
            if_unheld,
        } => relabel(view, run, code, *if_unheld, now, opened.timestamp()),
        Command::Fire { limit } => fire(view, now, opened.timestamp(), *limit, draws),
    }?;
    // The engine's own calls may take the reserve (D188).
    let engine = matches!(cmd, Command::Claim { .. } | Command::Fire { .. });
    check_room(view, &decision.entries, engine)?;
    Ok(decision)
}

/// Refuses entries that would number a journal entry past the last journal number in a run that
/// exists, or, for a caller's call, into the engine's reserve in a run they do not end, which a
/// claim or a fire may still need to end (D188). It counts each entry [`journal_entry`]
/// journals; a run the entries create starts its journal, and a fork checks its entry on its
/// source itself, where it knows whether the source has ended.
fn check_room<V: ExecutionView>(
    view: &V,
    entries: &[Entry],
    engine: bool,
) -> Result<(), Error<V::Error>> {
    let mut counts: Vec<(RunId, u32)> = Vec::new();
    let mut created = Vec::new();
    let mut ended = Vec::new();
    for entry in entries {
        match entry {
            Entry::RunCreated { run, .. } => created.push(*run),
            Entry::RunCompleted(RunCompleted { run, .. })
            | Entry::RunFailed(RunFailed { run, .. }) => ended.push(*run),
            _ => {}
        }
        if let Some((run, _)) = journal_entry(entry, None, None) {
            match counts.iter_mut().find(|(r, _)| *r == run) {
                Some((_, count)) => *count += 1,
                None => counts.push((run, 1)),
            }
        }
    }
    for (run, count) in counts {
        if created.contains(&run) {
            continue;
        }
        let length = view.journal_length(run).map_err(Error::Store)?;
        if !has_room(length, count, !engine && !ended.contains(&run)) {
            return Err(invalid("journal numbers are used up"));
        }
    }
    Ok(())
}

/// Whether a journal `length` entries long takes `count` more: up to the last journal number, and
/// for a run that stays `live` under a caller's call, short of the engine's reserve (D188).
pub(crate) const fn has_room(length: u32, count: u32, live: bool) -> bool {
    let last = if live {
        u32::MAX - ENGINE_RESERVE
    } else {
        u32::MAX
    };
    match length.checked_add(count) {
        Some(after) => after <= last,
        None => false,
    }
}

/// The timeouts whose effective deadlines have passed by `now`, at most `limit`, the earliest
/// first, then by run ID (T10). `now` and `opened` are the writer's two times, as a claim's
/// decision takes them, so "passed" means what "due" means to a claim (TMR-1). A run's effective
/// deadline is its deadline; a step's adds the open's protection ([`step_due_at`], T9). Only a
/// step deadline that counts is due ([`ExecutionView::step_deadlines`]). A run timeout or a step
/// timeout whose run's journal has no room for its fire is not due (D188).
///
/// # Errors
///
/// The view's error.
pub fn due<V: ExecutionView>(
    view: &V,
    now: Timestamp,
    opened: Timestamp,
    limit: FireLimit,
) -> Result<Vec<Due>, Error<V::Error>> {
    Ok(batch(view, now, opened, limit)?.0)
}

/// A fire's runs, and the earliest deadline it leaves pending.
type Batch = (Vec<Due>, Option<Timestamp>);

/// A function an event triggers, as [`ExecutionView::triggered`] reads it: its name, code label
/// and run timeout, what a run made of it needs.
pub type Triggered = (String, String, Option<u32>);

/// [`due`]'s batch, and the earliest deadline it leaves pending.
fn batch<V: ExecutionView>(
    view: &V,
    now: Timestamp,
    opened: Timestamp,
    limit: FireLimit,
) -> Result<Batch, Error<V::Error>> {
    let limit = usize::from(limit.get());
    // One more than the batch holds, of each kind, that a fire has room for: the first one left
    // is the next due. A run it has no room for is skipped, so a page may need reading again.
    let want = limit + 1;
    let mut more = u32::try_from(want).expect("a fire limit fits");
    let mut deadlines = loop {
        let runs = view.deadlines(more).map_err(Error::Store)?;
        let steps = view
            .step_deadlines(now, opened, more)
            .map_err(Error::Store)?;
        // Every row the view holds, or the most a read may ask for.
        let whole = |n: usize| n < more as usize || more == u32::MAX;
        let (read_runs, read_steps) = (runs.len(), steps.len());
        // No run is due twice: the view lists no step of a run whose own deadline has passed.
        let runs = fitting(
            view,
            runs.into_iter()
                .map(|(run, deadline)| Due::Run { run, deadline }),
        )?;
        let steps = fitting(
            view,
            steps
                .into_iter()
                .map(|(run, position, effective)| Due::Step {
                    run,
                    position,
                    effective,
                }),
        )?;
        if (whole(read_runs) || runs.len() >= want) && (whole(read_steps) || steps.len() >= want) {
            break runs.into_iter().chain(steps).collect::<Vec<_>>();
        }
        more = more.saturating_mul(2);
    };
    deadlines.sort_by_key(Due::order);
    let mut batch = Vec::new();
    for due in deadlines {
        let (at, _) = due.order();
        if at > now || batch.len() == limit {
            return Ok((batch, Some(at)));
        }
        batch.push(due);
    }
    Ok((batch, None))
}

/// The deadlines whose fire the run's journal has room for: a run timeout appends 1 entry, a step
/// timeout at most 2 (D188). A run without it is left out of fires and of the next deadline, so
/// the timer driver neither fires it nor waits on it; only a journal written before the engine's
/// reserve can be that full.
fn fitting<V: ExecutionView>(
    view: &V,
    deadlines: impl Iterator<Item = Due>,
) -> Result<Vec<Due>, Error<V::Error>> {
    let mut kept = Vec::new();
    for due in deadlines {
        let (run, count) = match due {
            Due::Run { run, .. } => (run, 1),
            Due::Step { run, .. } => (run, 2),
        };
        let length = view.journal_length(run).map_err(Error::Store)?;
        if has_room(length, count, false) {
            kept.push(due);
        }
    }
    Ok(kept)
}

/// The earliest effective deadline a fire would still take, passed or not, for a ledger opened at
/// `opened` judged at `now`: the timer driver's grounds to fire (T12). A run whose journal has no
/// room for its fire is left out, as [`due`] leaves it out.
///
/// # Errors
///
/// The view's error.
pub fn next_due<V: ExecutionView>(
    view: &V,
    now: Timestamp,
    opened: Timestamp,
) -> Result<Option<Timestamp>, Error<V::Error>> {
    let one = FireLimit::new(1).expect("1 is a fire limit");
    let (batch, next) = batch(view, now, opened, one)?;
    Ok(batch.first().map(|due| due.order().0).or(next))
}

/// When a step's deadline may fire, for a ledger opened at `opened`: the later of the deadline and
/// the open's time plus its execution's lease length, the claim's rule ([`lapses_at`], T9), so a
/// slow restart does not time out work that is still alive.
pub fn step_due_at(deadline: Timestamp, lease_seconds: u32, opened: Timestamp) -> Timestamp {
    deadline.max(after(opened, lease_seconds))
}

/// `Command::Fire`: each due run fails with `ironflowx.run_timed_out` alone, as the engine's
/// other failures write it, with its end event (TMR-4); each due step's attempt fails with
/// `ironflowx.step_timed_out`, retried as a `FailStep` would be while attempts remain, or, on the
/// last attempt or for a `once` step, recorded as the step's outcome, the run released due now
/// so the code sees it on its next begin (T5); all in one record. The writer decides it, so a call
/// it accepted before counts, and an ended run or a resolved step is not due (T7).
fn fire<V: ExecutionView>(
    view: &V,
    now: Timestamp,
    opened: Timestamp,
    limit: FireLimit,
    draws: Draws<'_>,
) -> Result<Decision, Error<V::Error>> {
    let (due, next_due) = batch(view, now, opened, limit)?;
    let mut decision = Decision {
        outcome: Outcome::Fired {
            fired: u32::try_from(due.len()).expect("a fire limit fits"),
            next_due,
        },
        entries: Vec::new(),
        engine_events: Vec::new(),
    };
    let Draws {
        run_ids,
        retry_jitter,
    } = draws;
    for due in due {
        let (id, deadline) = match due {
            Due::Run { run, deadline } => (run, deadline),
            Due::Step { run, position, .. } => {
                let run = view
                    .run(run)
                    .map_err(Error::Store)?
                    .expect("the view holds each run it lists");
                let step = step_at(view, &run, position)?;
                let deadline = step.deadline.expect("a step the view lists has a deadline");
                let error = RunError {
                    code: Some(STEP_TIMED_OUT.to_owned()),
                    message: format!(
                        "step {position} {:?} passed its deadline, {} ms after the epoch",
                        step.name,
                        deadline.as_millis()
                    ),
                    step: Some(StepRef {
                        position,
                        name: step.name,
                    }),
                };
                // As a report with no delay of its own: the policy's.
                let report = Failure {
                    code: None,
                    message: "",
                    final_failure: false,
                    retry_after_seconds: 0,
                };
                let draws = Draws {
                    run_ids: &mut *run_ids,
                    retry_jitter: &mut *retry_jitter,
                };
                if !step.once
                    && let Some(due_at) =
                        retry_due(view, &run, step.failures + 1, &report, now, draws)?
                {
                    decision.entries.push(Entry::RetryScheduled {
                        run: run.id,
                        error,
                        due_at,
                    });
                    continue;
                }
                // Final: the step's outcome, and the execution is over, as a release ends it.
                decision.entries.push(Entry::StepFailed {
                    run: run.id,
                    position,
                    error,
                });
                decision.entries.push(Entry::Released { run: run.id });
                continue;
            }
        };
        let run = view
            .run(id)
            .map_err(Error::Store)?
            .expect("the view holds each run it lists");
        let error = RunError {
            code: Some(RUN_TIMED_OUT.to_owned()),
            message: format!(
                "the run passed its deadline, {} ms after the epoch",
                deadline.as_millis()
            ),
            step: None,
        };
        decision.engine_events.push(failure_event(&run, &error));
        decision
            .entries
            .push(Entry::RunFailed(RunFailed { run: run.id, error }));
    }
    Ok(decision)
}

/// `ForkRun`: its rules, then the source, then the source's recorded steps, then the key
/// (architecture.md, "Fork"). A key that started or forked a run of the source's function
/// answers that run, whatever `from_step` and `code`; one of another function is `Conflict`.
/// The fork is a new run: its deadline is `now` plus the function's run timeout now (T6).
fn fork_run<V: ExecutionView>(
    view: &V,
    run_id: &str,
    from_step: u32,
    code: Option<&str>,
    key: Option<&str>,
    now: Timestamp,
    draws: Draws<'_>,
) -> Result<Decision, Error<V::Error>> {
    if !(1..=MAX_STEPS + 1).contains(&from_step) {
        return Err(refused(
            Refusal::invalid(format!("from_step must be between 1 and {}", MAX_STEPS + 1))
                .with_reason("from_step_out_of_range"),
        ));
    }
    if let Some(code) = code {
        label("a code label", code)?;
    }
    if let Some(key) = key {
        check_key("a fork's idempotency key", key).map_err(refused)?;
    }
    let source = get_run(view, run_id)?;
    let mut origins: Vec<OriginRange> = Vec::new();
    for position in 1..from_step {
        let origin = if position <= source.steps {
            view.recorded_origin(source.id, position)
                .map_err(Error::Store)?
        } else {
            None
        }
        .ok_or_else(|| {
            refused(
                Refusal::invalid("a preceding step has no recorded outcome")
                    .with_reason("steps_not_recorded")
                    .with_hint(format!("fork from step {position} or earlier")),
            )
        })?;
        if let Some(last) = origins.last_mut().filter(|last| last.origin == origin) {
            last.through = position;
        } else {
            origins.push(OriginRange {
                through: position,
                origin,
            });
        }
    }
    if let Some(first) = keyed_run(view, key, &source.function)? {
        return duplicate(first);
    }
    // The fork's entry on its source, which needs no reserve once it has ended (D188).
    let live = !matches!(source.status, Status::Completed | Status::Failed);
    if !has_room(source.journal_length, 1, live) {
        return Err(invalid("journal numbers are used up"));
    }
    let function = view
        .function(&source.function)
        .map_err(Error::Store)?
        .ok_or_else(|| refused(Refusal::not_found("function not found")))?
        .definition;
    let code = code.map_or(function.code, str::to_owned);
    let sequence = view
        .last_run_sequence()
        .map_err(Error::Store)?
        .checked_add(1)
        .ok_or_else(|| invalid("run sequences are used up"))?;
    let run = draws.run_ids.next().expect("draws yield a run ID per run");
    let mut entries = vec![Entry::RunForked(RunForked {
        run,
        sequence,
        function: source.function,
        code,
        source: ForkSource {
            run_id: source.id,
            step: from_step,
        },
        origins,
    })];
    entries.extend(deadline(run, function.run_timeout_seconds, now));
    if let Some(key) = key {
        entries.push(Entry::StartKey {
            key: key.to_owned(),
            run,
        });
    }
    let outcome = Outcome::RunStarted {
        run,
        duplicate: false,
    };
    answer(outcome, entries)
}

/// The run a start's or a fork's key already made, when it is of `function`; one of another
/// function is `Conflict` (D102). `None` for no key, or one no run holds.
fn keyed_run<V: ExecutionView>(
    view: &V,
    key: Option<&str>,
    function: &str,
) -> Result<Option<RunId>, Error<V::Error>> {
    let Some(key) = key else {
        return Ok(None);
    };
    let Some((first, of)) = view.started(key).map_err(Error::Store)? else {
        return Ok(None);
    };
    if of != function {
        let r = Refusal::conflict("this key made a run of another function")
            .with_reason("idempotency_key_other_function")
            .with_hint("use another key");
        return Err(refused(r));
    }
    Ok(Some(first))
}

/// The first run of a repeated key, appending nothing.
fn duplicate<E>(run: RunId) -> Result<Decision, Error<E>> {
    let outcome = Outcome::RunStarted {
        run,
        duplicate: true,
    };
    answer(outcome, Vec::new())
}

/// When a claim may take a running run: once its lease's deadline, and `opened` plus the lease's
/// length, have both been reached (RUN-18). The claim rule's predicate, which the memory adapter's
/// `claimable` and a relabel with `if_unheld` share; the SQL adapter writes it as a query.
pub fn lapses_at(run: &Run, opened: Timestamp) -> Option<Timestamp> {
    let length = i64::from(run.lease_seconds) * 1_000;
    let protected = Timestamp::from_millis(opened.as_millis().saturating_add(length));
    run.lease_until.map(|deadline| deadline.max(protected))
}

/// `RelabelRun`, checked in its order: the label's rules, the run exists, it has not ended, it is
/// not on that label already, and with `if_unheld`, no execution holds it (architecture.md,
/// "Relabel"). This decision is the one that writes, so no claim or renewal lands between the
/// read of the run and the append (OPR-13).
fn relabel<V: ExecutionView>(
    view: &V,
    id: &str,
    code: &str,
    if_unheld: bool,
    now: Timestamp,
    opened: Timestamp,
) -> Result<Decision, Error<V::Error>> {
    label("a code label", code)?;
    let not_found = || refused(Refusal::not_found("run not found"));
    let id: RunId = id.parse().map_err(|_| not_found())?;
    let mut run = view.run(id).map_err(Error::Store)?.ok_or_else(not_found)?;
    run.journal_length = view.journal_length(id).map_err(Error::Store)?;
    if matches!(run.status, Status::Completed | Status::Failed) {
        let r = Refusal::conflict("the run has ended").with_reason("run_ended");
        // A fork appends an entry to its source, so a full journal takes none (D188).
        let r = if has_room(run.journal_length, 1, false) {
            r.with_hint("this run has ended: fork it")
        } else {
            r
        };
        return Err(refused(r));
    }
    if run.code == code {
        // The run as `GetRun` reads it, the open step's deadline included.
        let step_deadline = open_deadline(view, &run)?;
        return answer(
            Outcome::Relabelled {
                run: Run {
                    step_deadline,
                    ..run
                },
                changed: false,
            },
            Vec::new(),
        );
    }
    let ended = run.status == Status::Running;
    if if_unheld && ended && lapses_at(&run, opened).is_none_or(|at| at > now) {
        let r = Refusal::conflict("an execution holds the run")
            .with_hint("an execution holds this run")
            .with_reason("run_held");
        return Err(refused(r));
    }
    // As `GetRun` reads it once the relabel's one journal entry is folded.
    let journal_length = run
        .journal_length
        .checked_add(1)
        .ok_or_else(|| invalid("journal numbers are used up"))?;
    let entry = Entry::RunRelabelled {
        run: run.id,
        from: run.code.clone(),
        to: code.to_owned(),
        ended,
    };
    let mut after = Run {
        code: code.to_owned(),
        lost_leases: 0,
        journal_length,
        ..run
    };
    if ended {
        after.status = Status::Queued;
        after.due_at = Some(now);
        after.lease_until = None;
        after.relabelled = true;
    }
    let outcome = Outcome::Relabelled {
        run: after,
        changed: true,
    };
    answer(outcome, vec![entry])
}

/// `StartRun`: every rule, then the function exists, then the key (architecture.md, "Creating
/// runs"). A key that started or forked a run of this function answers that run, whatever the
/// input; one of another function is `Conflict` (D102).
fn start_run<V: ExecutionView>(
    view: &V,
    function: &str,
    input: Option<&[u8]>,
    key: Option<&str>,
    now: Timestamp,
    draws: Draws<'_>,
) -> Result<Decision, Error<V::Error>> {
    let input = input.unwrap_or(NULL);
    check_value("run input", input, MAX_DATA_BYTES).map_err(refused)?;
    if let Some(key) = key {
        check_key("a start's idempotency key", key).map_err(refused)?;
    }
    let function = view
        .function(function)
        .map_err(Error::Store)?
        .ok_or_else(|| refused(Refusal::not_found("function not found")))?;
    if let Some(first) = keyed_run(view, key, &function.definition.name)? {
        return duplicate(first);
    }
    let sequence = view.last_run_sequence().map_err(Error::Store)?;
    let sequence = sequence
        .checked_add(1)
        .ok_or_else(|| invalid("run sequences are used up"))?;
    let run = draws.run_ids.next().expect("draws yield a run ID per run");
    let mut entries = vec![Entry::RunCreated {
        run,
        sequence,
        function: function.definition.name,
        code: function.definition.code,
        origin: Origin::Input(input.to_vec()),
    }];
    entries.extend(deadline(run, function.definition.run_timeout_seconds, now));
    if let Some(key) = key {
        entries.push(Entry::StartKey {
            key: key.to_owned(),
            run,
        });
    }
    let outcome = Outcome::RunStarted {
        run,
        duplicate: false,
    };
    answer(outcome, entries)
}

/// A new run's deadline companion, when its function has a run timeout: the creation's time plus
/// that timeout (T6).
fn deadline(run: RunId, run_timeout_seconds: Option<u32>, now: Timestamp) -> Option<Entry> {
    run_timeout_seconds.map(|seconds| Entry::RunDeadline {
        run,
        deadline: after(now, seconds),
    })
}

/// A claim after its request's checks: the first run it may take, in the view's order. Taking a
/// running run counts a lost lease; the tenth in a row fails the run instead, with its event, and
/// the claim goes on to the next, in the same record, until it has failed
/// [`MAX_FAILED_BY_CLAIM`].
fn claim<V: ExecutionView>(
    view: &V,
    pairs: &[(String, String)],
    lease_seconds: u32,
    now: Timestamp,
    opened: Timestamp,
) -> Result<Decision, Error<V::Error>> {
    let mut entries = Vec::new();
    let mut engine_events = Vec::new();
    let mut failed = 0;
    // The view does not see what this decision failed: it skips as many.
    while failed < MAX_FAILED_BY_CLAIM {
        let Some(run) = view
            .claimable(pairs, now, opened, failed)
            .map_err(Error::Store)?
        else {
            break;
        };
        if run.status == Status::Running {
            let lost_leases = run.lost_leases.saturating_add(1);
            entries.push(Entry::LeaseLost {
                run: run.id,
                lost_leases,
            });
            if lost_leases >= MAX_LOST_LEASES {
                let error = RunError {
                    code: Some(EXECUTOR_LOST.to_owned()),
                    message: format!("the run lost {lost_leases} leases in a row without progress"),
                    step: None,
                };
                engine_events.push(failure_event(&run, &error));
                entries.push(Entry::RunFailed(RunFailed { run: run.id, error }));
                failed += 1;
                continue;
            }
        }
        let execution = run
            .execution
            .checked_add(1)
            .ok_or_else(|| invalid("execution numbers are used up"))?;
        let lease_until = after(now, lease_seconds);
        let origin = match run.origin {
            Origin::Event(id) => Origin::Event(view.run_event(id).map_err(Error::Store)?),
            Origin::Input(input) => Origin::Input(input),
        };
        let claim = Claim {
            lease: Lease {
                run: run.id,
                execution,
            },
            function: run.function,
            code: run.code,
            origin,
            lease_until,
            renew_after_seconds: lease_seconds / 3,
        };
        entries.push(Entry::Claimed {
            run: run.id,
            execution,
            lease_until,
        });
        return Ok(Decision {
            outcome: Outcome::Claimed(Some(claim)),
            entries,
            engine_events,
        });
    }
    Ok(Decision {
        outcome: Outcome::Claimed(None),
        entries,
        engine_events,
    })
}

/// `ironflowx.run.failed` for `run`. Function names and code labels hold no NUL (`label`), and
/// neither does an engine's error, so event rules take this data.
fn failure_event(run: &Run, error: &RunError) -> EngineEmit {
    engine_event(EngineEvent::RunFailed {
        run_id: run.id,
        function: run.function.clone(),
        code: run.code.clone(),
        error_code: error.code.clone(),
        error_message: error.message.clone(),
    })
}

/// `Heartbeat`: 1 to [`MAX_LEASES`] different leases, each through the fence; one record renews
/// every running one, and a refused one is its own item's error.
fn heartbeat<V: ExecutionView>(
    view: &V,
    leases: &[String],
    by: &Emitter,
    now: Timestamp,
) -> Result<Decision, Error<V::Error>> {
    if !(1..=MAX_LEASES).contains(&leases.len()) {
        return Err(invalid(format!(
            "a heartbeat names 1 to {MAX_LEASES} leases"
        )));
    }
    let mut named = BTreeSet::new();
    if !leases.iter().all(|l| named.insert(l.as_str())) {
        return Err(invalid("a lease is named twice"));
    }
    let mut entries = Vec::new();
    let mut results = Vec::new();
    for lease in leases {
        let result = match fence(view, lease, by) {
            Ok(fenced) if fenced.run().status == Status::Running => {
                let run = fenced.run();
                let lease_until = after(now, run.lease_seconds);
                entries.push(Entry::LeaseRenewed {
                    run: run.id,
                    lease_until,
                });
                Ok(lease_until)
            }
            Ok(fenced) => Err(over_refusal(fenced.run())),
            Err(Error::Refused(r)) => Err(r),
            Err(e) => return Err(e),
        };
        results.push(result);
    }
    answer(Outcome::Renewed(results), entries)
}

/// The renewal of a running run's lease: now plus its length.
fn renewal(run: &Run, now: Timestamp) -> Entry {
    Entry::LeaseRenewed {
        run: run.id,
        lease_until: after(now, run.lease_seconds),
    }
}

fn put_function<V: ExecutionView>(
    view: &V,
    definition: &Definition,
    now: Timestamp,
    by: &Emitter,
) -> Result<Decision, Error<V::Error>> {
    label("a function name", &definition.name)?;
    label("a code label", &definition.code)?;
    if definition.triggers.len() > MAX_TRIGGERS {
        return Err(invalid(format!(
            "a function has at most {MAX_TRIGGERS} triggers"
        )));
    }
    let mut triggers = BTreeSet::new();
    for trigger in &definition.triggers {
        check_name(trigger).map_err(refused)?;
        if !triggers.insert(trigger.clone()) {
            return Err(invalid(format!("the trigger {trigger:?} is repeated")));
        }
    }
    policy(definition)?;
    if definition
        .run_timeout_seconds
        .is_some_and(|s| s != 0 && !RUN_TIMEOUT_SECONDS.contains(&s))
    {
        return Err(invalid(format!(
            "run_timeout_seconds is {} to {}, or 0 for none",
            RUN_TIMEOUT_SECONDS.start(),
            RUN_TIMEOUT_SECONDS.end()
        )));
    }
    let step_timeout_seconds =
        step_timeout("step_timeout_seconds", definition.step_timeout_seconds)?;
    let definition = Definition {
        triggers: triggers.into_iter().collect(),
        run_timeout_seconds: definition.run_timeout_seconds.filter(|&s| s != 0),
        step_timeout_seconds,
        ..definition.clone()
    };
    let current = view.function(&definition.name).map_err(Error::Store)?;
    if let Some(function) = current.as_ref().filter(|f| f.definition == definition) {
        let outcome = Outcome::FunctionPut {
            function: function.clone(),
            changed: false,
        };
        return answer(outcome, Vec::new());
    }
    // The caps hold after every put, so no emit meets more triggers than they allow (RUN-12). The
    // writer decides one command at a time, so no put lands between these reads and the append.
    if current.is_none() && view.function_count().map_err(Error::Store)? >= MAX_FUNCTIONS {
        let r = Refusal::resource_exhausted(format!(
            "an environment holds at most {MAX_FUNCTIONS} functions"
        ));
        return Err(refused(r));
    }
    for trigger in &definition.triggers {
        let others = view
            .triggered_by(trigger, &definition.name)
            .map_err(Error::Store)?;
        if others >= MAX_PER_EVENT {
            // More than one to free only in a store already over the cap (a log from before it).
            let free = others - MAX_PER_EVENT + 1;
            let r = Refusal::resource_exhausted(format!(
                "an event name triggers at most {MAX_PER_EVENT} functions"
            ))
            .with_hint(format!(
                "{trigger:?} triggers {others} other functions already: put {free} of them without it first"
            ));
            return Err(refused(r));
        }
    }
    let function = Function {
        definition: definition.clone(),
        put_at: now,
        put_by: by.clone(),
    };
    let outcome = Outcome::FunctionPut {
        function,
        changed: true,
    };
    // Kind 1's fields stay as they were; the timeouts ride in its companion (T13).
    let mut entries = vec![Entry::FunctionPut(Definition {
        run_timeout_seconds: None,
        step_timeout_seconds: None,
        ..definition.clone()
    })];
    let (step, run) = (
        definition.step_timeout_seconds,
        definition.run_timeout_seconds,
    );
    if step.is_some() || run.is_some() {
        entries.push(Entry::FunctionTimeouts {
            function: definition.name,
            step,
            run,
        });
    }
    answer(outcome, entries)
}

/// The retry policy's ranges, each field as put; a default is never checked, as it is never
/// stored (D99).
fn policy<E>(d: &Definition) -> Result<(), Error<E>> {
    let fields = [
        ("max_attempts", d.max_attempts, MAX_ATTEMPTS),
        (
            "first_delay_seconds",
            d.first_delay_seconds,
            FIRST_DELAY_SECONDS,
        ),
        ("max_delay_seconds", d.max_delay_seconds, MAX_DELAY_SECONDS),
    ];
    for (what, value, range) in fields {
        if value.is_some_and(|v| !range.contains(&v)) {
            return Err(invalid(format!(
                "{what} is {} to {}",
                range.start(),
                range.end()
            )));
        }
    }
    if let (Some(first), Some(max)) = (d.first_delay_seconds, d.max_delay_seconds)
        && max < first
    {
        return Err(invalid(
            "max_delay_seconds may not be below first_delay_seconds",
        ));
    }
    Ok(())
}

/// A function name or a code label: 1 to [`MAX_FUNCTION_NAME_BYTES`] bytes of `[A-Za-z0-9._-]`,
/// so `name@code` splits one way.
fn label<E>(what: &str, text: &str) -> Result<(), Error<E>> {
    if is_label(text) {
        return Ok(());
    }
    Err(invalid(format!(
        "{what} is 1 to {MAX_FUNCTION_NAME_BYTES} bytes of letters, digits, '.', '_' and '-'"
    )))
}

fn is_label(text: &str) -> bool {
    (1..=MAX_FUNCTION_NAME_BYTES).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A function's name and a code label, as a claim names them.
type Pair = (String, String);

/// A claim's pairs and lease length, or why the claim is outside the rules. The engine waits; a
/// wait is only checked here.
fn check_claim<E>(
    functions: &[String],
    lease_seconds: Option<u32>,
    wait_seconds: Option<u32>,
) -> Result<(Vec<Pair>, u32), Error<E>> {
    let pairs = pairs(functions)?;
    let lease_seconds = lease_seconds.unwrap_or(DEFAULT_LEASE_SECONDS);
    if !LEASE_SECONDS.contains(&lease_seconds) {
        return Err(invalid("a lease is 10 to 900 seconds"));
    }
    if wait_seconds.is_some_and(|w| !WAIT_SECONDS.contains(&w)) {
        return Err(invalid(wait_range()));
    }
    Ok((pairs, lease_seconds))
}

/// What a claim's or a read's wait outside [`WAIT_SECONDS`] is told.
fn wait_range() -> String {
    let (least, most) = WAIT_SECONDS.into_inner();
    format!("a wait is {least} to {most} seconds")
}

/// What a read of a run waits for: its journal length to differ from `seen`, for at most
/// `seconds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunWait {
    pub seen: u32,
    pub seconds: u32,
}

/// The wait a read of a run asks for, or why it is outside the rules: `None` answers at once,
/// for no `wait_seconds` or 0, whatever `seen_journal_length` says. A wait takes a claim's range
/// of seconds, and one that waits needs the journal length the caller last saw.
///
/// # Errors
///
/// `Invalid` for a wait outside a claim's range, and with reason
/// `wait_without_seen_journal_length` for one that waits and names no journal length.
pub fn run_wait(
    seen_journal_length: Option<u32>,
    wait_seconds: Option<u32>,
) -> Result<Option<RunWait>, Refusal> {
    let Some(seconds) = wait_seconds else {
        return Ok(None);
    };
    if !WAIT_SECONDS.contains(&seconds) {
        return Err(Refusal::invalid(wait_range()));
    }
    if seconds == 0 {
        return Ok(None);
    }
    let Some(seen) = seen_journal_length else {
        return Err(
            Refusal::invalid("a wait needs the journal length the caller last saw")
                .with_reason("wait_without_seen_journal_length")
                .with_hint("read the run, then wait from its journal_length"),
        );
    };
    Ok(Some(RunWait { seen, seconds }))
}

/// A claim's `name@code` pairs: 1 to [`MAX_PAIRS`], none repeated.
fn pairs<E>(functions: &[String]) -> Result<Vec<Pair>, Error<E>> {
    if !(1..=MAX_PAIRS).contains(&functions.len()) {
        return Err(invalid(format!(
            "a claim names 1 to {MAX_PAIRS} functions as name@code"
        )));
    }
    let mut pairs = BTreeSet::new();
    for pair in functions {
        let (name, code) = pair
            .split_once('@')
            .ok_or_else(|| invalid(format!("{pair:?} is not name@code")))?;
        label("a function name", name)?;
        label("a code label", code)?;
        if !pairs.insert((name.to_owned(), code.to_owned())) {
            return Err(invalid(format!("{pair:?} is named twice")));
        }
    }
    Ok(pairs.into_iter().collect())
}

/// `seconds` after `at`.
fn after(at: Timestamp, seconds: u32) -> Timestamp {
    Timestamp::from_millis(at.as_millis().saturating_add(i64::from(seconds) * 1_000))
}

use fenced::{Fenced, fence};

/// The fence, apart from the rules: its type's field is private to this module, so only [`fence`]
/// makes a [`Fenced`], and no rule of an execution call reaches a run without the fence (RUN-1).
mod fenced {
    use ironflowx_core::{Emitter, Lease};

    use super::{Error, ExecutionView, Refusal, Run, refused};

    /// A run an execution call may act on.
    pub(super) struct Fenced {
        run: Run,
    }

    impl Fenced {
        pub(super) const fn run(&self) -> &Run {
            &self.run
        }
    }

    /// The fence, in the decision that writes, and in its order: the lease parses and its run
    /// exists, else `NotFound`; its execution is the run's current one, else `Conflict`; the
    /// call's attribution is the claim's, else `Conflict`.
    pub(super) fn fence<V: ExecutionView>(
        view: &V,
        lease: &str,
        by: &Emitter,
    ) -> Result<Fenced, Error<V::Error>> {
        let not_found = || refused(Refusal::not_found("run not found"));
        let lease: Lease = lease.parse().map_err(|_| not_found())?;
        let run = view
            .run(lease.run)
            .map_err(Error::Store)?
            .ok_or_else(not_found)?;
        // A run never claimed is at execution 0, which no lease names.
        if lease.execution != run.execution {
            let r = Refusal::conflict("the lease is not the run's current execution")
                .with_hint("this execution was superseded: stop working on this run");
            return Err(refused(r));
        }
        if run.claimed_by.as_ref() != Some(by) {
            let r = Refusal::conflict("the lease is held by another key")
                .with_hint("another key holds this lease");
            return Err(refused(r));
        }
        Ok(Fenced { run })
    }
}

fn ended(run: &Run) -> RunEnd {
    RunEnd {
        run: run.id,
        status: run.status,
        error: run.error.clone(),
    }
}

/// The running run fails with `error`, in one record with its event (RUN-2); the
/// call that failed it answers `ended`, as `answer` makes it.
fn end_failed<E>(
    run: &Run,
    error: RunError,
    answer: impl FnOnce(RunEnd) -> Outcome,
) -> Result<Decision, Error<E>> {
    let event = failure_event(run, &error);
    let end = RunEnd {
        run: run.id,
        status: Status::Failed,
        error: Some(error.clone()),
    };
    Ok(Decision {
        outcome: answer(end),
        entries: vec![Entry::RunFailed(RunFailed { run: run.id, error })],
        engine_events: vec![event],
    })
}

/// A step's recorded outcome as `BeginStep` answers it, or `None` while it is open.
fn recorded(step: &Step) -> Option<Begun> {
    match (&step.output, &step.error) {
        (Some(output), _) => Some(Begun::Completed {
            output: output.clone(),
        }),
        (None, Some(error)) => Some(Begun::Failed {
            error: error.clone(),
        }),
        (None, None) => None,
    }
}

/// Why a call of the run's current execution is refused once it no longer holds the run: while a
/// step timeout's mark lasts, because it timed out (T15).
fn over_refusal(run: &Run) -> Refusal {
    if run.timed_out && run.status == Status::Queued {
        Refusal::conflict("this execution timed out")
            .with_hint("this execution timed out: stop working on this run")
    } else {
        Refusal::conflict("the execution is over").with_hint("this execution is over")
    }
}

fn over<E>(run: &Run) -> Error<E> {
    refused(over_refusal(run))
}

/// A decision with no engine event: every one but a run's end.
fn answer<E>(outcome: Outcome, entries: Vec<Entry>) -> Result<Decision, Error<E>> {
    Ok(Decision {
        outcome,
        entries,
        engine_events: Vec::new(),
    })
}

/// The step at `position`, which the run counts: begun that many.
fn step_at<V: ExecutionView>(view: &V, run: &Run, position: u32) -> Result<Step, Error<V::Error>> {
    view.step(run.id, position).map_err(Error::Store)
}

/// A `BeginStep`'s step, as the request has it.
struct Begin<'a> {
    position: u32,
    name: &'a str,
    once: bool,
    input: Option<&'a [u8]>,
    /// A sleep, checked.
    sleep: Option<Sleep>,
    /// The begin's own step timeout, checked: `None` for none.
    timeout_seconds: Option<u32>,
}

/// What a begin sends beside its sleep fields, which a sleep refuses.
#[derive(Clone, Copy)]
struct StepFields {
    once: bool,
    input: bool,
    timeout: bool,
}

/// A begin's sleep, checked.
#[derive(Clone, Copy)]
enum Sleep {
    /// Scheduled: due then.
    Due(Timestamp),
    /// A `sleep_until` at the begin's time or before it: over as it begins.
    Passed,
}

/// A begin's sleep fields, checked before the fence: the sleep, or `None` for a step that is not
/// a sleep (architecture.md, "Sleep").
fn sleep_due<E>(
    seconds: Option<u32>,
    until: Option<Timestamp>,
    fields: StepFields,
    now: Timestamp,
) -> Result<Option<Sleep>, Error<E>> {
    let sleep = match (seconds, until) {
        (None, None) => return Ok(None),
        // Only a time the request names can have passed; `after` saturates.
        (Some(seconds), None) if SLEEP_SECONDS.contains(&seconds) => {
            Sleep::Due(after(now, seconds))
        }
        (None, Some(until)) if until <= now => Sleep::Passed,
        (None, Some(until)) if until <= after(now, *SLEEP_SECONDS.end()) => Sleep::Due(until),
        _ => {
            let (min, max) = (SLEEP_SECONDS.start(), SLEEP_SECONDS.end());
            let r = Refusal::invalid(format!(
                "a sleep is sleep_seconds, {min} to {max}, or sleep_until, at most {max} seconds \
                 ahead, not both"
            ));
            return Err(refused(r.with_reason("sleep_out_of_range")));
        }
    };
    if fields.once || fields.input || fields.timeout {
        let r = Refusal::invalid("a sleep has no once, no input and no timeout_seconds");
        return Err(refused(r.with_reason("sleep_with_step_fields")));
    }
    Ok(Some(sleep))
}

/// A step timeout as sent, a function's or a begin's (`what` names it): `None` for none, absent or
/// 0; else 1 to a day.
fn step_timeout<E>(what: &str, seconds: Option<u32>) -> Result<Option<u32>, Error<E>> {
    match seconds {
        None | Some(0) => Ok(None),
        Some(s) if STEP_TIMEOUT_SECONDS.contains(&s) => Ok(Some(s)),
        Some(_) => Err(invalid(format!(
            "{what} is {} to {}, or 0 for none",
            STEP_TIMEOUT_SECONDS.start(),
            STEP_TIMEOUT_SECONDS.end()
        ))),
    }
}

/// A begin's deadline: its time plus the lower of its function's step timeout, read now, and its
/// own, when either is set (T5).
fn begin_deadline<V: ExecutionView>(
    view: &V,
    run: &Run,
    timeout_seconds: Option<u32>,
    now: Timestamp,
) -> Result<Option<Timestamp>, Error<V::Error>> {
    let default = view
        .function(&run.function)
        .map_err(Error::Store)?
        .expect("a run's function cannot be deleted")
        .definition
        .step_timeout_seconds;
    let applied = default.into_iter().chain(timeout_seconds).min();
    Ok(applied.map(|seconds| after(now, seconds)))
}

/// A `StepBegan`, then its deadline's companion when it has one (T13).
fn began(entry: Entry, deadline: Option<Timestamp>) -> Vec<Entry> {
    let Entry::StepBegan { run, position, .. } = entry else {
        unreachable!("only a begin has a deadline")
    };
    let deadline = deadline.map(|deadline| Entry::StepDeadline {
        run,
        position,
        deadline,
    });
    std::iter::once(entry).chain(deadline).collect()
}

/// `BeginStep` after the fence: the Steps table (architecture.md, "Steps", "Sleep").
fn begin_step<V: ExecutionView>(
    view: &V,
    fenced: &Fenced,
    begin: &Begin<'_>,
    now: Timestamp,
) -> Result<Decision, Error<V::Error>> {
    let &Begin {
        position,
        name,
        once,
        input,
        sleep,
        timeout_seconds,
    } = begin;
    let run = fenced.run();
    match run.status {
        Status::Completed | Status::Failed => {
            return answer(Outcome::StepBegun(Begun::Ended(ended(run))), Vec::new());
        }
        Status::Queued => return Err(over(run)),
        Status::Running => {}
    }
    let n = run.steps;
    let begun = |attempt, timeout_at| {
        Outcome::StepBegun(Begun::Run {
            attempt,
            timeout_at,
        })
    };
    let ended = |end| Outcome::StepBegun(Begun::Ended(end));
    if position <= n {
        let step = step_at(view, run, position)?;
        // The name before the outcome, so no step answers with another's (RUN-4).
        if step.name != name {
            let error = RunError {
                code: Some(STEP_ORDER.to_owned()),
                message: format!("step {position} is {:?}, not {name:?}", step.name),
                step: Some(StepRef {
                    position,
                    name: step.name,
                }),
            };
            return end_failed(run, error, ended);
        }
        if let Some(outcome) = recorded(&step) {
            return answer(Outcome::StepBegun(outcome), Vec::new());
        }
        // A sleep answers by what its first begin recorded, whatever this one asks. A claim takes
        // the run only once it is due (RUN-1), so the sleep is over: it completes, once (TMR-5).
        if step.sleep_until.is_some() {
            let entry = Entry::StepCompleted {
                run: run.id,
                position,
                output: NULL.to_vec(),
            };
            let outcome = Outcome::StepBegun(Begun::Completed {
                output: NULL.to_vec(),
            });
            return answer(outcome, vec![entry, renewal(run, now)]);
        }
        // Only step `n` can be open: one step at a time.
        let attempt = step.failures + 1;
        if step.execution == run.execution {
            return answer(begun(attempt, step.deadline), Vec::new());
        }
        let Step {
            name, once, input, ..
        } = step;
        // Begun by an earlier execution, which may have done its work (RUN-5).
        if once {
            let error = RunError {
                code: Some(UNKNOWN_OUTCOME.to_owned()),
                message: format!(
                    "step {position} {name:?} is once, and an earlier execution began it with no \
                     outcome recorded"
                ),
                step: Some(StepRef { position, name }),
            };
            let entry = Entry::StepFailed {
                run: run.id,
                position,
                error: error.clone(),
            };
            let outcome = Outcome::StepBegun(Begun::Failed { error });
            return answer(outcome, vec![entry, renewal(run, now)]);
        }
        // The first begin's name, `once` and input stand; the deadline is this begin's.
        let entry = Entry::StepBegan {
            run: run.id,
            position,
            name,
            once,
            input,
            execution: run.execution,
        };
        let deadline = begin_deadline(view, run, timeout_seconds, now)?;
        let mut entries = began(entry, deadline);
        entries.push(renewal(run, now));
        return answer(begun(attempt, deadline), entries);
    }
    if position > n.saturating_add(1) {
        return Err(invalid(format!(
            "step {position} is past the next position, {}",
            n.saturating_add(1)
        )));
    }
    if n > 0 && !step_at(view, run, n)?.resolved() {
        return Err(invalid(format!("one step at a time: step {n} is open")));
    }
    if position > MAX_STEPS {
        let error = RunError {
            code: Some(TOO_MANY_STEPS.to_owned()),
            message: format!("a run has at most {MAX_STEPS} steps"),
            step: None,
        };
        return end_failed(run, error, ended);
    }
    let entry = Entry::StepBegan {
        run: run.id,
        position,
        name: name.to_owned(),
        once,
        input: input.map(<[u8]>::to_vec),
        execution: run.execution,
    };
    // A sleep whose time has passed is over as it begins: it completes, and the execution goes on.
    if let Some(Sleep::Passed) = sleep {
        let completed = Entry::StepCompleted {
            run: run.id,
            position,
            output: NULL.to_vec(),
        };
        let outcome = Outcome::StepBegun(Begun::Completed {
            output: NULL.to_vec(),
        });
        return answer(outcome, vec![entry, completed, renewal(run, now)]);
    }
    if let Some(Sleep::Due(due_at)) = sleep {
        // The execution ends here, as a release ends it, so no lease is renewed (T4).
        let sleep = Entry::SleepScheduled {
            run: run.id,
            position,
            due_at,
        };
        return answer(
            Outcome::StepBegun(Begun::Sleeping { due_at }),
            vec![entry, sleep],
        );
    }
    let deadline = begin_deadline(view, run, timeout_seconds, now)?;
    let mut entries = began(entry, deadline);
    entries.push(renewal(run, now));
    answer(begun(1, deadline), entries)
}

/// `CompleteStep` after the fence. The first outcome of a step stands.
fn complete_step<V: ExecutionView>(
    view: &V,
    fenced: &Fenced,
    position: u32,
    output: &[u8],
    now: Timestamp,
) -> Result<Decision, Error<V::Error>> {
    let run = fenced.run();
    let step = begun_step(view, run, position)?;
    if let Some(outcome) = step.as_ref().and_then(step_outcome) {
        return answer(outcome, Vec::new());
    }
    if run.status != Status::Running {
        return Err(over(run));
    }
    match step {
        Some(step) if step.execution == run.execution => {
            let entry = Entry::StepCompleted {
                run: run.id,
                position,
                output: output.to_vec(),
            };
            let outcome = Outcome::StepCompleted {
                output: output.to_vec(),
            };
            answer(outcome, vec![entry, renewal(run, now)])
        }
        _ => Err(invalid(format!(
            "step {position} is not open in this execution"
        ))),
    }
}

fn begun_step<V: ExecutionView>(
    view: &V,
    run: &Run,
    position: u32,
) -> Result<Option<Step>, Error<V::Error>> {
    (position <= run.steps)
        .then(|| step_at(view, run, position))
        .transpose()
}

fn step_outcome(step: &Step) -> Option<Outcome> {
    match recorded(step)? {
        Begun::Completed { output } => Some(Outcome::StepCompleted { output }),
        Begun::Failed { error } => Some(Outcome::StepFailed { error }),
        Begun::Run { .. } | Begun::Ended(_) | Begun::Sleeping { .. } => {
            unreachable!("only recorded outcomes")
        }
    }
}

struct Failure<'a> {
    code: Option<&'a str>,
    message: &'a str,
    final_failure: bool,
    retry_after_seconds: u32,
}

impl<'a> Failure<'a> {
    fn checked<E>(
        code: Option<&'a str>,
        message: &'a str,
        final_failure: bool,
        retry_after_seconds: Option<u32>,
    ) -> Result<Self, Error<E>> {
        if let Some(code) = code {
            if !(1..=MAX_ERROR_CODE_BYTES).contains(&code.len()) || code.contains('\0') {
                return Err(invalid(format!(
                    "an error code is 1 to {MAX_ERROR_CODE_BYTES} bytes with no NUL"
                )));
            }
            if is_engine_code(code) {
                return Err(invalid(
                    "an executor's error code cannot start with ironflowx.",
                ));
            }
        }
        if !(1..=MAX_ERROR_MESSAGE_BYTES).contains(&message.len()) || message.contains('\0') {
            return Err(invalid(format!(
                "an error message is 1 to {MAX_ERROR_MESSAGE_BYTES} bytes with no NUL"
            )));
        }
        let retry_after_seconds = retry_after_seconds.unwrap_or(0);
        if !MAX_DELAY_SECONDS.contains(&retry_after_seconds) && retry_after_seconds != 0 {
            return Err(invalid("retry_after_seconds is 0 to 86400 seconds"));
        }
        Ok(Self {
            code,
            message,
            final_failure,
            retry_after_seconds,
        })
    }

    fn error(&self, step: Option<StepRef>) -> RunError {
        RunError {
            code: self.code.map(str::to_owned),
            message: self.message.to_owned(),
            step,
        }
    }
}

enum RunFailure<'a> {
    Step(u32),
    Body(Failure<'a>),
}

fn retry_answer<E>(run: &Run) -> Result<Decision, Error<E>> {
    let due_at = run.due_at.expect("a retry is due");
    answer(Outcome::Retried { due_at }, Vec::new())
}

fn report_step<V: ExecutionView>(
    view: &V,
    fenced: &Fenced,
    position: u32,
    failure: Failure<'_>,
    now: Timestamp,
    draws: Draws<'_>,
) -> Result<Decision, Error<V::Error>> {
    let run = fenced.run();
    let step = begun_step(view, run, position)?;
    if let Some(outcome) = step.as_ref().and_then(step_outcome) {
        return answer(outcome, Vec::new());
    }
    if run.status != Status::Running {
        // The engine's retry of a timed-out attempt is not this report taken (T15).
        return if run.retry == Some(RetryTarget::Step(position)) && !run.timed_out {
            retry_answer(run)
        } else {
            Err(over(run))
        };
    }
    let step = step
        .filter(|step| step.execution == run.execution)
        .ok_or_else(|| invalid(format!("step {position} is not open in this execution")))?;
    let error = failure.error(Some(StepRef {
        position,
        name: step.name,
    }));
    if !step.once
        && !failure.final_failure
        && let Some(due_at) = retry_due(view, run, step.failures + 1, &failure, now, draws)?
    {
        return queue_retry(run, error, due_at);
    }
    let entry = Entry::StepFailed {
        run: run.id,
        position,
        error: error.clone(),
    };
    answer(
        Outcome::StepFailed { error },
        vec![entry, renewal(run, now)],
    )
}

fn report_run<V: ExecutionView>(
    view: &V,
    fenced: &Fenced,
    failure: RunFailure<'_>,
    now: Timestamp,
    draws: Draws<'_>,
) -> Result<Decision, Error<V::Error>> {
    let run = fenced.run();
    match run.status {
        Status::Completed | Status::Failed => {
            return answer(Outcome::RunEnded(ended(run)), Vec::new());
        }
        Status::Queued => {
            return if run.retry == Some(RetryTarget::Body) {
                retry_answer(run)
            } else {
                Err(over(run))
            };
        }
        Status::Running => {}
    }
    let (error, body) = match failure {
        RunFailure::Step(position) => {
            let error = begun_step(view, run, position)?
                .and_then(|step| step.error)
                .ok_or_else(|| invalid(format!("step {position} has no recorded failure")))?;
            (error, false)
        }
        RunFailure::Body(failure) => {
            let error = failure.error(None);
            if !failure.final_failure
                && let Some(due_at) =
                    retry_due(view, run, run.body_failures + 1, &failure, now, draws)?
            {
                return queue_retry(run, error, due_at);
            }
            (error, true)
        }
    };
    let mut decision = end_failed(run, error, Outcome::RunEnded)?;
    decision
        .entries
        .insert(0, Entry::TerminalFailureReported { run: run.id, body });
    Ok(decision)
}

fn retry_due<V: ExecutionView>(
    view: &V,
    run: &Run,
    failures: u32,
    report: &Failure<'_>,
    now: Timestamp,
    draws: Draws<'_>,
) -> Result<Option<Timestamp>, Error<V::Error>> {
    let Function { definition, .. } = view
        .function(&run.function)
        .map_err(Error::Store)?
        .expect("a run's function cannot be deleted");
    if failures >= definition.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS) {
        return Ok(None);
    }
    let first = definition.first_delay_seconds.unwrap_or(1);
    let longest = definition.max_delay_seconds.unwrap_or(300_u32.max(first));
    let seconds = first
        .saturating_mul(2_u32.saturating_pow(failures - 1))
        .min(longest);
    let millis = i64::from(seconds) * 1_000;
    // Map the full draw to [-1, 1) and scale it to one tenth of the capped delay.
    let draw = i64::from(
        draws
            .retry_jitter
            .next()
            .expect("draws yield jitter per retry"),
    );
    let jitter = (millis / 10) * (draw - 32_768) / 32_768;
    let delay = (millis + jitter).max(i64::from(report.retry_after_seconds) * 1_000);
    Ok(Some(Timestamp::from_millis(
        now.as_millis().saturating_add(delay),
    )))
}

fn queue_retry<E>(run: &Run, error: RunError, due_at: Timestamp) -> Result<Decision, Error<E>> {
    let entry = Entry::RetryScheduled {
        run: run.id,
        error,
        due_at,
    };
    answer(Outcome::Retried { due_at }, vec![entry])
}

/// `CompleteRun` after the fence: its `steps` count first, then the open step.
fn complete<V: ExecutionView>(
    view: &V,
    fenced: &Fenced,
    steps: u32,
    output: &[u8],
) -> Result<Decision, Error<V::Error>> {
    let run = fenced.run();
    match run.status {
        Status::Completed | Status::Failed => {
            return answer(Outcome::RunEnded(ended(run)), Vec::new());
        }
        Status::Queued => return Err(over(run)),
        Status::Running => {}
    }
    let n = run.steps;
    if steps > n {
        return Err(invalid(format!(
            "the run has begun {n} steps, fewer than {steps}"
        )));
    }
    if steps < n {
        // The code finished without asking for a step an earlier execution began (D110).
        let skipped = step_at(view, run, steps + 1)?;
        let error = RunError {
            code: Some(STEP_ORDER.to_owned()),
            message: format!(
                "the code completed after {steps} steps, but step {} {:?} was begun",
                skipped.position, skipped.name
            ),
            step: Some(StepRef {
                position: skipped.position,
                name: skipped.name,
            }),
        };
        return end_failed(run, error, Outcome::RunEnded);
    }
    if n > 0 && !step_at(view, run, n)?.resolved() {
        return Err(invalid(format!("step {n} is open")));
    }
    let completed = RunCompleted {
        run: run.id,
        output: output.to_vec(),
    };
    // Function names and code labels hold no NUL (`label`), so event rules take this data.
    let event = engine_event(EngineEvent::RunCompleted {
        run_id: run.id,
        function: run.function.clone(),
        code: run.code.clone(),
    });
    // The run's last error stands, as `GetRun` and a repeat of this call read it.
    let end = RunEnd {
        run: run.id,
        status: Status::Completed,
        error: run.error.clone(),
    };
    Ok(Decision {
        outcome: Outcome::RunEnded(end),
        entries: vec![Entry::RunCompleted(completed)],
        engine_events: vec![event],
    })
}

/// The runs an emit's new events create, in its decision (D100): for each event in order, one run
/// of each function triggered by its name, in function-name order, queued and due at once. Only an
/// emit's new events come here, so an idempotent repeat creates no run, and neither does an engine
/// event, which no trigger can name besides (D104). Every limit on triggers is checked at put, so
/// none refuses an emit here (RUN-12). `now` is the emit's record's time, from which a run's
/// deadline counts.
///
/// # Errors
///
/// `Invalid` when run sequences are used up, or the view's error.
///
/// # Panics
///
/// If `draws` runs out.
pub fn trigger<V: ExecutionView>(
    view: &V,
    events: &[NewEvent],
    now: SequencedTime,
    draws: Draws<'_>,
) -> Result<Vec<Entry>, Error<V::Error>> {
    let mut sequence = view.last_run_sequence().map_err(Error::Store)?;
    let mut entries = Vec::new();
    for event in events {
        for (function, code, timeout) in view.triggered(&event.name).map_err(Error::Store)? {
            sequence = sequence
                .checked_add(1)
                .ok_or_else(|| invalid("run sequences are used up"))?;
            let run = draws.run_ids.next().expect("draws yield a run ID per run");
            entries.push(Entry::RunCreated {
                run,
                sequence,
                function,
                code,
                origin: Origin::Event(event.id),
            });
            entries.extend(deadline(run, timeout, now.timestamp()));
        }
    }
    Ok(entries)
}

/// Applies a record's entries, in order, to the read store, with the journal entry each one
/// makes (O1). `time` and `by` are the record's. A lease renewal makes no journal entry (O2).
///
/// # Errors
///
/// The tables' error.
pub fn fold<T: ExecutionTables>(
    tables: &mut T,
    entries: &[Stored],
    time: Timestamp,
    by: &Emitter,
) -> Result<(), T::Error> {
    for (i, Stored(entry)) in entries.iter().enumerate() {
        apply(tables, entry, time, by)?;
        // A claim of a running run, or the failure its tenth lost lease is, follows the
        // `LeaseLost` of the same run in its record.
        let lost_leases = match i.checked_sub(1).map(|j| &entries[j].0) {
            Some(Entry::LeaseLost { run, lost_leases }) if Some(*run) == entry_run(entry) => {
                Some(*lost_leases)
            }
            _ => None,
        };
        // A begin's deadline is its companion's, right after it (T13).
        let deadline = match (entry, entries.get(i + 1).map(|next| &next.0)) {
            (
                Entry::StepBegan { run, position, .. },
                Some(Entry::StepDeadline {
                    run: r,
                    position: p,
                    deadline,
                }),
            ) if r == run && p == position => Some(*deadline),
            _ => None,
        };
        if let Some((run, recorded)) = journal_entry(entry, lost_leases, deadline) {
            tables.journal(run, time, by, &recorded)?;
        }
        // A final step timeout's release follows its `StepFailed`, which only a fire writes with
        // this code (D111): the execution it ended is timed out (T15).
        if let (Entry::Released { run }, Some(Entry::StepFailed { run: r, error, .. })) =
            (entry, i.checked_sub(1).map(|j| &entries[j].0))
            && r == run
            && error.code.as_deref() == Some(STEP_TIMED_OUT)
        {
            tables.time_out(*run)?;
        }
    }
    Ok(())
}

/// Whether each companion in a record's entries follows the entry it adds to, as [`decide`] writes
/// it (D169): a `SleepScheduled` or a `StepDeadline` right after the `StepBegan` of its run and
/// position, a `FunctionTimeouts` right after the `FunctionPut` of its function, and a
/// `RunDeadline` right after the `RunCreated` or `RunForked` of its run. Alone, a sleep would turn
/// a step an earlier record began, and that begin's journal entry, into a sleep, and a timeout or
/// a deadline would change a function, run or begin an earlier record made.
#[must_use]
pub fn companions_paired(entries: &[Stored]) -> bool {
    entries.iter().enumerate().all(|(i, Stored(entry))| {
        let before = i.checked_sub(1).map(|j| &entries[j].0);
        match entry {
            Entry::SleepScheduled { run, position, .. } => matches!(
                before,
                Some(Entry::StepBegan { run: r, position: p, .. }) if r == run && p == position
            ),
            Entry::FunctionTimeouts { function, .. } => {
                matches!(before, Some(Entry::FunctionPut(d)) if d.name == *function)
            }
            Entry::RunDeadline { run, .. } => match before {
                Some(Entry::RunCreated { run: r, .. }) => r == run,
                Some(Entry::RunForked(fork)) => fork.run == *run,
                _ => false,
            },
            Entry::StepDeadline { run, position, .. } => matches!(
                before,
                Some(Entry::StepBegan { run: r, position: p, .. }) if r == run && p == position
            ),
            _ => true,
        }
    })
}

/// The run an entry is about, if any.
const fn entry_run(entry: &Entry) -> Option<RunId> {
    match entry {
        Entry::RunForked(fork) => Some(fork.run),
        Entry::FunctionPut(_) | Entry::StartKey { .. } | Entry::FunctionTimeouts { .. } => None,
        Entry::RunCreated { run, .. }
        | Entry::Claimed { run, .. }
        | Entry::LeaseRenewed { run, .. }
        | Entry::LeaseLost { run, .. }
        | Entry::Released { run }
        | Entry::SleepScheduled { run, .. }
        | Entry::StepBegan { run, .. }
        | Entry::StepCompleted { run, .. }
        | Entry::StepFailed { run, .. }
        | Entry::RetryScheduled { run, .. }
        | Entry::TerminalFailureReported { run, .. }
        | Entry::RunRelabelled { run, .. }
        | Entry::RunDeadline { run, .. }
        | Entry::StepDeadline { run, .. } => Some(*run),
        Entry::RunCompleted(c) => Some(c.run),
        Entry::RunFailed(f) => Some(f.run),
    }
}

/// The journal entry an entry makes, and its run: none for a renewal, a lost lease (its claim
/// or failure holds it), a report's bookkeeping, a put, its timeouts, a start key or a deadline
/// (the creation's or the begin's entry reads it). `deadline`: a begin's, from its companion.
fn journal_entry(
    entry: &Entry,
    lost_leases: Option<u32>,
    deadline: Option<Timestamp>,
) -> Option<(RunId, Recorded)> {
    let recorded = match entry {
        Entry::RunForked(_) => return None,
        Entry::FunctionPut(_)
        | Entry::FunctionTimeouts { .. }
        | Entry::RunDeadline { .. }
        | Entry::StepDeadline { .. }
        | Entry::StartKey { .. }
        | Entry::LeaseRenewed { .. }
        | Entry::LeaseLost { .. }
        | Entry::TerminalFailureReported { .. } => return None,
        Entry::RunCreated { function, code, .. } => Recorded::Created {
            function: function.clone(),
            code: code.clone(),
        },
        Entry::Claimed {
            execution,
            lease_until,
            ..
        } => Recorded::Claimed {
            execution: *execution,
            lease_until: *lease_until,
            lost_leases,
        },
        Entry::Released { .. } => Recorded::Released,
        Entry::SleepScheduled { due_at, .. } => Recorded::Slept { due_at: *due_at },
        Entry::StepBegan { position, .. } => Recorded::StepBegan {
            position: *position,
            deadline,
        },
        Entry::StepCompleted { position, .. } => Recorded::StepCompleted {
            position: *position,
        },
        Entry::StepFailed {
            position, error, ..
        } => Recorded::StepFailed {
            position: *position,
            error: error.clone(),
            due_at: None,
        },
        Entry::RetryScheduled { error, due_at, .. } => match &error.step {
            Some(step) => Recorded::StepFailed {
                position: step.position,
                error: error.clone(),
                due_at: Some(*due_at),
            },
            None => Recorded::BodyFailed {
                error: error.clone(),
                due_at: *due_at,
            },
        },
        Entry::RunRelabelled {
            from, to, ended, ..
        } => Recorded::Relabelled {
            from: from.clone(),
            to: to.clone(),
            ended: *ended,
        },
        Entry::RunCompleted(_) => Recorded::Completed,
        Entry::RunFailed(failed) => Recorded::Failed {
            error: failed.error.clone(),
            lost_leases,
        },
    };
    Some((entry_run(entry)?, recorded))
}

/// Applies one entry to the run tables.
fn apply<T: ExecutionTables>(
    tables: &mut T,
    entry: &Entry,
    time: Timestamp,
    by: &Emitter,
) -> Result<(), T::Error> {
    match entry {
        // Only what kind 1 encodes: the timeouts are its companion's (T13), so an entry folds as
        // it would decoded.
        Entry::FunctionPut(definition) => tables.put_function(&Function {
            definition: Definition {
                run_timeout_seconds: None,
                step_timeout_seconds: None,
                ..definition.clone()
            },
            put_at: time,
            put_by: by.clone(),
        }),
        Entry::RunForked(fork) => {
            tables.create_fork(fork, time, by)?;
            let RunForked {
                run,
                source,
                code,
                origins,
                ..
            } = fork;
            tables.journal(
                source.run_id,
                time,
                by,
                &Recorded::ForkTo {
                    run: *run,
                    step: source.step,
                },
            )?;
            tables.journal(
                *run,
                time,
                by,
                &Recorded::ForkFrom {
                    code: code.clone(),
                    source: *source,
                },
            )?;
            let mut first = 1;
            for range in origins {
                for position in first..=range.through {
                    tables.carry_step(*run, position, range.origin)?;
                    tables.journal(
                        *run,
                        time,
                        by,
                        &Recorded::Carried {
                            position,
                            origin: range.origin,
                        },
                    )?;
                }
                first = range.through + 1;
            }
            Ok(())
        }
        Entry::RunCreated {
            run,
            sequence,
            function,
            code,
            origin,
        } => tables.create_run(&Run {
            forked_from: None,
            id: *run,
            sequence: *sequence,
            function: function.clone(),
            code: code.clone(),
            status: Status::Queued,
            origin: origin.clone(),
            created_at: time,
            created_by: by.clone(),
            due_at: Some(time),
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
        }),
        Entry::Claimed {
            run,
            execution,
            lease_until,
        } => {
            // `decide` set the deadline to the record's time plus the length, in whole seconds,
            // so a log written before the length was kept reads the same. A deadline that
            // saturated at the last timestamp reads short: rounded up, and never below 10
            // seconds, a renewal from the record's time still reaches it. A deadline before the
            // record's time, which only a damaged or hand-made log holds, reads as 10 too (D127).
            let millis = lease_until
                .as_millis()
                .saturating_sub(time.as_millis())
                .max(0);
            let seconds = millis.saturating_add(999) / 1_000;
            let lease_seconds = u32::try_from(seconds)
                .unwrap_or(u32::MAX)
                .clamp(*LEASE_SECONDS.start(), *LEASE_SECONDS.end());
            tables.claim(*run, *execution, *lease_until, lease_seconds, by)
        }
        Entry::LeaseRenewed { run, lease_until } => tables.renew(*run, *lease_until),
        Entry::LeaseLost { run, lost_leases } => tables.lose_lease(*run, *lost_leases),
        Entry::Released { run } => tables.release(*run, time),
        Entry::StepBegan {
            run,
            position,
            name,
            once,
            input,
            execution,
        } => tables.begin_step(
            *run,
            &Step {
                position: *position,
                name: name.clone(),
                once: *once,
                input: input.clone(),
                execution: *execution,
                failures: 0,
                output: None,
                error: None,
                sleep_until: None,
                deadline: None,
            },
        ),
        Entry::SleepScheduled {
            run,
            position,
            due_at,
        } => tables.sleep(*run, *position, *due_at),
        Entry::StepCompleted {
            run,
            position,
            output,
        } => tables.complete_step(*run, *position, output),
        Entry::StepFailed {
            run,
            position,
            error,
        } => {
            let counts = counts_attempt(error.code.as_deref());
            tables.fail_step(*run, *position, error, counts)
        }
        Entry::RetryScheduled { run, error, due_at } => {
            let target = error
                .step
                .as_ref()
                .map_or(RetryTarget::Body, |step| RetryTarget::Step(step.position));
            tables.retry(*run, error, *due_at, target)?;
            // Only the engine writes its own codes (D111), and only a fire this one (T15).
            if error.code.as_deref() == Some(STEP_TIMED_OUT) {
                tables.time_out(*run)?;
            }
            Ok(())
        }
        Entry::TerminalFailureReported { run, body } => {
            tables.terminal_failure_reported(*run, *body)
        }
        Entry::RunCompleted(completed) => {
            tables.complete_run(completed.run, &completed.output, time)
        }
        Entry::RunFailed(failed) => tables.fail_run(failed.run, &failed.error, time),
        Entry::StartKey { key, run } => tables.start_key(key, *run),
        Entry::RunRelabelled { run, to, ended, .. } => {
            tables.relabel(*run, to, ended.then_some(time))
        }
        Entry::FunctionTimeouts {
            function,
            step,
            run,
        } => {
            if let Some(seconds) = step {
                tables.set_step_timeout(function, *seconds)?;
            }
            match run {
                Some(seconds) => tables.set_run_timeout(function, *seconds),
                None => Ok(()),
            }
        }
        Entry::RunDeadline { run, deadline } => tables.set_deadline(*run, *deadline),
        Entry::StepDeadline {
            run,
            position,
            deadline,
        } => tables.set_step_deadline(*run, *position, *deadline),
    }
}

/// Reads one function by name. An unknown name is `NotFound`.
///
/// # Errors
///
/// `NotFound`, or the view's error.
pub fn get_function<V: ExecutionView>(view: &V, name: &str) -> Result<Function, Error<V::Error>> {
    view.function(name)
        .map_err(Error::Store)?
        .ok_or_else(|| refused(Refusal::not_found("function not found")))
}

/// One page of functions, in name order. `next` continues after the last one; `None` on the last
/// page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionPage {
    pub functions: Vec<Function>,
    pub next: Option<String>,
}

/// Lists functions in name order. `limit` is 20 when `None` and at most 200. A cursor that does
/// not decode, or names an incarnation other than `token`, is `Invalid`, as an events cursor is.
///
/// # Errors
///
/// `Invalid` for a bad cursor, or the view's error.
pub fn list_functions<V: ExecutionView>(
    view: &V,
    token: IncarnationToken,
    limit: Option<NonZeroU32>,
    cursor: Option<&str>,
) -> Result<FunctionPage, Error<V::Error>> {
    let after = cursor
        .map(|c| {
            // Only the form this module writes: a name a put takes.
            let name = cursor::read(c, token).filter(|name| is_label(name));
            name.ok_or_else(|| invalid("invalid cursor"))
        })
        .transpose()?;
    let limit = limit.map_or(DEFAULT_PAGE, |l| l.get().min(MAX_PAGE));
    // One more than the page holds tells whether a page follows, so a full last page carries no
    // cursor.
    let mut functions = view
        .functions_after(after, limit + 1)
        .map_err(Error::Store)?;
    let more = functions.len() > limit as usize;
    functions.truncate(limit as usize);
    let last = functions.last().filter(|_| more);
    let next = last.map(|f| cursor::write(token, &f.definition.name));
    Ok(FunctionPage { functions, next })
}

/// Reads one run by ID. An unknown ID, or one that does not parse, is `NotFound`.
///
/// # Errors
///
/// `NotFound`, or the view's error.
pub fn get_run<V: ExecutionView>(view: &V, id: &str) -> Result<Run, Error<V::Error>> {
    let not_found = || refused(Refusal::not_found("run not found"));
    let id = id.parse().map_err(|_| not_found())?;
    let mut run = view.run(id).map_err(Error::Store)?.ok_or_else(not_found)?;
    run.step_deadline = open_deadline(view, &run)?;
    run.journal_length = view.journal_length(id).map_err(Error::Store)?;
    Ok(run)
}

/// [`Run::step_deadline`]: while the run is running, its open step's deadline, if its current
/// execution's begin set one.
fn open_deadline<V: ExecutionView>(
    view: &V,
    run: &Run,
) -> Result<Option<Timestamp>, Error<V::Error>> {
    if run.status != Status::Running || run.step.is_none() {
        return Ok(None);
    }
    let step = step_at(view, run, run.steps)?;
    Ok(step.deadline.filter(|_| step.execution == run.execution))
}

/// A page of a run's journal, oldest first, and with `position` only that step's entries: each
/// of its begins, failures and its completion (O3). `limit` is 20 when `None` and at most 200, and
/// a page stops before its inputs, outputs and errors pass 3 MiB, with at least one entry if any
/// is left: the events page's rule (D159). Each entry's execution is that of the latest claim at
/// or before it, and a failure's attempt counts the failures before it of the same step that
/// count, or of the body. In this order: a run ID that does not parse is `NotFound`; a cursor that
/// does not decode, names an incarnation other than `token`, or is another run's, is `Invalid`; a
/// `position` of 0 is `Invalid` with reason `position_out_of_range`; an unknown run is
/// `NotFound`. A position the run never reached is an empty page. Entries left
/// without their run are the view's error.
///
/// # Errors
///
/// `NotFound`, `Invalid`, or the view's error.
///
/// # Panics
///
/// If the store holds a completion without its output.
pub fn get_run_journal<V: ExecutionView>(
    view: &V,
    token: IncarnationToken,
    id: &str,
    position: Option<u32>,
    limit: Option<NonZeroU32>,
    cursor: Option<&str>,
) -> Result<JournalPage, Error<V::Error>> {
    let not_found = || refused(Refusal::not_found("run not found"));
    let id: RunId = id.parse().map_err(|_| not_found())?;
    let after = cursor
        .map(|c| journal_cursor(c, token, id).ok_or_else(|| invalid("invalid cursor")))
        .transpose()?
        .unwrap_or(0);
    if position == Some(0) {
        let r = Refusal::invalid("a position is at least 1").with_reason("position_out_of_range");
        return Err(refused(r));
    }
    let Some(run) = view.run(id).map_err(Error::Store)? else {
        // Entries left without their run are a store that lost a row, which the read reports.
        let mut one = PageBudget::new(NonZeroU32::new(1));
        view.journal_rows(id, None, 0, &mut one)
            .map_err(Error::Store)?;
        return Err(not_found());
    };
    let mut budget = PageBudget::new(limit);
    let rows = view
        .journal_rows(run.id, position, after, &mut budget)
        .map_err(Error::Store)?;
    // The rows before the page: the claim a first row's execution is, and each failure before it
    // of a step on the page, or of the body.
    let failed: BTreeSet<u32> = rows
        .iter()
        .filter_map(|row| match row.recorded {
            Recorded::StepFailed { position, .. } => Some(position),
            _ => None,
        })
        .collect();
    let before = match after {
        0 => JournalBefore::default(),
        _ => {
            let positions: Vec<u32> = failed.into_iter().collect();
            view.journal_before(run.id, after, &positions)
                .map_err(Error::Store)?
        }
    };
    let mut execution = before.execution;
    let mut step_failures = std::collections::BTreeMap::<u32, u32>::new();
    for (position, code, count) in before.step_failures {
        // As `fold` counts it: an engine's failure of a step is no attempt of its own, but for a
        // step timeout's.
        if counts_attempt(code.as_deref()) {
            *step_failures.entry(position).or_default() += count;
        }
    }
    let mut body_failures = before.body_failures;
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let kind = match row.recorded {
            Recorded::ForkTo { run, step } => JournalKind::ForkTo { run, step },
            Recorded::ForkFrom { code, source } => JournalKind::ForkFrom {
                code,
                source,
                function: run.function.clone(),
                origin: run.origin.clone(),
                deadline: run.deadline,
            },
            Recorded::Carried { position, origin } => {
                let step = view.step(origin, position).map_err(Error::Store)?;
                JournalKind::Carried {
                    position,
                    origin,
                    name: step.name,
                    once: step.once,
                    input: step.input,
                    output: step.output,
                    error: step.error,
                }
            }
            Recorded::Created { function, code } => JournalKind::Created {
                function,
                code,
                origin: run.origin.clone(),
                deadline: run.deadline,
            },
            Recorded::Claimed {
                execution: claimed,
                lease_until,
                lost_leases,
            } => {
                execution = claimed;
                if position.is_some() {
                    // Read for the execution of the step's entries after it, not to show.
                    continue;
                }
                JournalKind::Claimed {
                    execution,
                    lease_until,
                    lost_leases,
                }
            }
            Recorded::Released => JournalKind::Released {
                execution,
                due_at: row.at,
            },
            Recorded::Slept { due_at } => JournalKind::Released { execution, due_at },
            Recorded::StepBegan { position, deadline } => {
                let step = view.step(run.id, position).map_err(Error::Store)?;
                JournalKind::StepBegan {
                    execution,
                    position,
                    name: step.name,
                    once: step.once,
                    input: step.input,
                    sleep_until: step.sleep_until,
                    deadline,
                }
            }
            Recorded::StepCompleted { position } => {
                let step = view.step(run.id, position).map_err(Error::Store)?;
                JournalKind::StepCompleted {
                    execution,
                    position,
                    output: step.output.expect("a completed step has its output"),
                }
            }
            Recorded::StepFailed {
                position,
                error,
                due_at,
            } => {
                // As `fold` counts it: an engine's failure of a step is no attempt of its own, but
                // for a step timeout's.
                let failures = step_failures.entry(position).or_default();
                let attempt = *failures + 1;
                if counts_attempt(error.code.as_deref()) {
                    *failures += 1;
                }
                JournalKind::StepFailed {
                    execution,
                    position,
                    error,
                    attempt,
                    due_at,
                }
            }
            Recorded::BodyFailed { error, due_at } => {
                body_failures += 1;
                JournalKind::BodyFailed {
                    execution,
                    error,
                    attempt: body_failures,
                    due_at,
                }
            }
            Recorded::Relabelled { from, to, ended } => JournalKind::Relabelled {
                from,
                to,
                execution: ended.then_some(execution),
            },
            Recorded::Completed => JournalKind::Completed {
                execution,
                output: run.output.clone().expect("a completed run has its output"),
            },
            // The run's last entry: its row holds the count as it ended, which the error alone
            // does not tell (a step's error stored without its step by a 0.4 writer).
            Recorded::Failed { error, lost_leases } => JournalKind::Failed {
                execution,
                error,
                lost_leases,
                body_failures: run.body_failures,
            },
        };
        entries.push(JournalEntry {
            number: row.number,
            at: row.at,
            by: row.by,
            kind,
        });
    }
    // Refused: an entry is left. So a full last page carries no cursor.
    let last = entries.last().filter(|_| budget.refused());
    let next = last.map(|e| cursor::write(token, format_args!("{id}.{}", e.number)));
    Ok(JournalPage { entries, next })
}

/// The last number a journal cursor names, if it is `token`'s and `run`'s as
/// [`get_run_journal`] writes one: `<run>.<number>` after the token, the number with no sign and
/// no leading zero.
fn journal_cursor(c: &str, token: IncarnationToken, run: RunId) -> Option<u32> {
    let (cursor_run, number) = cursor::read(c, token)?.rsplit_once('.')?;
    let parsed: u32 = number.parse().ok()?;
    (cursor_run == run.to_string() && number == parsed.to_string()).then_some(parsed)
}

/// The run a journal adds up to: what [`get_run`] reads, but for the lease's deadline after a
/// renewal, which no entry holds (OPR-1), and the run's sequence, which none holds either: 0.
/// `None` for entries that do not begin with the run's creation. It works from the entries alone
/// and shares no code with [`fold`]'s run tables.
pub fn replay(run: RunId, entries: impl IntoIterator<Item = JournalEntry>) -> Option<Run> {
    let mut entries = entries.into_iter();
    let JournalEntry {
        number,
        at,
        by,
        kind,
    } = entries.next()?;
    let (function, code, origin, forked_from, deadline) = match kind {
        JournalKind::Created {
            function,
            code,
            origin,
            deadline,
        } => (function, code, origin, None, deadline),
        JournalKind::ForkFrom {
            function,
            code,
            origin,
            source,
            deadline,
        } => (function, code, origin, Some(source), deadline),
        _ => return None,
    };
    let mut r = Run {
        id: run,
        forked_from,
        sequence: 0,
        function,
        code,
        status: Status::Queued,
        origin,
        created_at: at,
        created_by: by,
        due_at: Some(at),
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
        deadline,
        timed_out: false,
        step_deadline: None,
        journal_length: number,
    };
    for JournalEntry {
        number,
        at,
        by,
        kind,
    } in entries
    {
        r.journal_length = number;
        // Only a begin leaves a step deadline that counts, until the next entry that moves the
        // run or resolves its step.
        if !matches!(
            kind,
            JournalKind::ForkTo { .. }
                | JournalKind::Relabelled {
                    execution: None,
                    ..
                }
        ) {
            r.step_deadline = None;
        }
        match kind {
            JournalKind::Created { .. } | JournalKind::ForkFrom { .. } => return None,
            JournalKind::ForkTo { .. } => {}
            JournalKind::Carried { position, .. } => r.steps = position,
            JournalKind::Claimed {
                execution,
                lease_until,
                lost_leases,
            } => {
                r.status = Status::Running;
                (r.execution, r.lease_until, r.claimed_by) =
                    (execution, Some(lease_until), Some(by));
                // Whole seconds from the claim's time, within the lengths a claim takes.
                let millis = lease_until
                    .as_millis()
                    .saturating_sub(at.as_millis())
                    .max(0);
                r.lease_seconds = u32::try_from(millis.saturating_add(999) / 1_000)
                    .unwrap_or(u32::MAX)
                    .clamp(*LEASE_SECONDS.start(), *LEASE_SECONDS.end());
                (r.due_at, r.retry, r.relabelled, r.timed_out) = (None, None, false, false);
                r.lost_leases = lost_leases.unwrap_or(r.lost_leases);
            }
            JournalKind::Released { due_at, .. } => {
                (r.status, r.due_at, r.lease_until) = (Status::Queued, Some(due_at), None);
            }
            JournalKind::StepBegan {
                position,
                name,
                deadline,
                ..
            } => {
                (r.steps, r.step, r.step_deadline) = (position, Some(name), deadline);
            }
            JournalKind::StepCompleted { .. } => (r.step, r.lost_leases) = (None, 0),
            JournalKind::StepFailed {
                position,
                error,
                due_at,
                ..
            } => {
                // Only a fire writes this code, retried or final, and either ends the execution
                // (T15); a final one's `released` follows.
                r.timed_out |= error.code.as_deref() == Some(STEP_TIMED_OUT);
                (r.error, r.lost_leases) = (Some(error), 0);
                match due_at {
                    // A retried step stays open.
                    Some(due_at) => {
                        r.status = Status::Queued;
                        (r.due_at, r.lease_until) = (Some(due_at), None);
                        r.retry = Some(RetryTarget::Step(position));
                    }
                    None => r.step = None,
                }
            }
            JournalKind::BodyFailed { error, due_at, .. } => {
                (r.status, r.due_at, r.lease_until) = (Status::Queued, Some(due_at), None);
                (r.error, r.lost_leases, r.retry) = (Some(error), 0, Some(RetryTarget::Body));
                r.body_failures += 1;
            }
            JournalKind::Relabelled { to, execution, .. } => {
                (r.code, r.lost_leases) = (to, 0);
                if execution.is_some() {
                    (r.status, r.due_at, r.lease_until) = (Status::Queued, Some(at), None);
                    r.relabelled = true;
                }
            }
            JournalKind::Completed { output, .. } => {
                (r.status, r.output) = (Status::Completed, Some(output));
                (r.ended_at, r.lease_until) = (Some(at), None);
            }
            JournalKind::Failed {
                error,
                lost_leases,
                body_failures,
                ..
            } => {
                // An executor's report, unlike the engine's own failures, ends its losing streak.
                // The engine fails a run itself only for its tenth lost lease, step order, too
                // many steps, or its run timeout.
                let engine = lost_leases.is_some()
                    || matches!(
                        error.code.as_deref(),
                        Some(STEP_ORDER | TOO_MANY_STEPS | RUN_TIMED_OUT)
                    );
                if let Some(lost) = lost_leases {
                    r.lost_leases = lost;
                }
                if !engine {
                    r.lost_leases = 0;
                }
                r.body_failures = body_failures;
                (r.status, r.error) = (Status::Failed, Some(error));
                (r.ended_at, r.lease_until) = (Some(at), None);
                // A run timeout fails a queued run too.
                (r.due_at, r.retry) = (None, None);
            }
        }
    }
    Some(r)
}

/// A run as a list shows it: without its input or output, and its error without its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    pub id: RunId,
    /// Creation order: a number per environment from 1.
    pub sequence: u64,
    pub function: String,
    pub code: String,
    pub status: Status,
    /// The event that created it; `None` for a started run.
    pub event: Option<EventId>,
    pub created_at: Timestamp,
    pub created_by: Emitter,
    /// While queued.
    pub due_at: Option<Timestamp>,
    /// The current execution's number; 0 before the first claim.
    pub execution: u32,
    /// While running.
    pub lease_until: Option<Timestamp>,
    pub lost_leases: u32,
    pub steps: u32,
    /// The open step's name, if one is open.
    pub step: Option<String>,
    /// The last error, once one is recorded: its code, if it has one, and the step it names.
    pub error: Option<ListedError>,
    pub ended_at: Option<Timestamp>,
    /// Failures reported outside steps.
    pub body_failures: u32,
}

/// A run's error as a list shows it: its code and the step it names, without its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedError {
    /// Absent when the failure was reported without one.
    pub code: Option<String>,
    pub step: Option<StepRef>,
}

/// Which runs a list holds: those that match each filter that is set. The function and the event
/// ID are text as sent: one that names nothing, or does not parse, matches no run. A code label
/// keeps a label's rules, and matches the runs on that label now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunFilter {
    pub function: Option<String>,
    pub code: Option<String>,
    pub status: Option<Status>,
    pub event_id: Option<String>,
}

/// One page of runs, newest first. `next` continues after the last one; `None` on the last page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPage {
    pub runs: Vec<RunSummary>,
    pub next: Option<String>,
}

/// Lists the runs `filter` keeps, newest first by run sequence. `limit` is 20 when `None` and at
/// most 200. A cursor that does not decode, or names an incarnation other than `token`, is
/// `Invalid`, as an events cursor is; a cursor is checked before the filters. An event ID that does
/// not parse matches no run: the page is empty. A code label outside a label's rules is `Invalid`,
/// as a put's is.
///
/// # Errors
///
/// `Invalid` for a bad cursor or code label, or the view's error.
pub fn list_runs<V: ExecutionView>(
    view: &V,
    token: IncarnationToken,
    filter: &RunFilter,
    limit: Option<NonZeroU32>,
    cursor: Option<&str>,
) -> Result<RunPage, Error<V::Error>> {
    let before = cursor
        .map(|c| cursor::read_sequence(c, token).ok_or_else(|| invalid("invalid cursor")))
        .transpose()?;
    if let Some(code) = &filter.code {
        label("a code label", code)?;
    }
    let limit = limit.map_or(DEFAULT_PAGE, |l| l.get().min(MAX_PAGE));
    let event = match filter.event_id.as_deref().map(str::parse) {
        None => None,
        Some(Ok(id)) => Some(id),
        Some(Err(_)) => {
            return Ok(RunPage {
                runs: Vec::new(),
                next: None,
            });
        }
    };
    // One more than the page holds tells whether a page follows, so a full last page carries no
    // cursor.
    let mut runs = view
        .runs_before(
            filter.function.as_deref(),
            filter.code.as_deref(),
            filter.status,
            event,
            before,
            limit + 1,
        )
        .map_err(Error::Store)?;
    let more = runs.len() > limit as usize;
    runs.truncate(limit as usize);
    let last = runs.last().filter(|_| more);
    let next = last.map(|r| cursor::write(token, r.sequence));
    Ok(RunPage { runs, next })
}

/// A claim's `(name, code)` pairs, in order, for a claim that waits to read with (D113): the
/// claim is checked as [`decide`] checks it.
///
/// # Errors
///
/// `Invalid` for a claim outside the rules, or a command that is no claim.
pub fn claim_pairs(claim: &Command) -> Result<Vec<(String, String)>, Refusal> {
    let Command::Claim {
        functions,
        lease_seconds,
        wait_seconds,
    } = claim
    else {
        return Err(Refusal::invalid("not a claim"));
    };
    match check_claim::<std::convert::Infallible>(functions, *lease_seconds, *wait_seconds) {
        Ok((pairs, _)) => Ok(pairs),
        Err(Error::Refused(r)) => Err(r),
        Err(Error::Store(never)) => match never {},
    }
}
