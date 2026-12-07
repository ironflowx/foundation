//! The read store: `read.db`, derived from the log and never trusted over it (D14).

use std::fmt;
use std::path::Path;

use ironflowx_core::{ContentType, Emitter, EnvRef, EventId, RunId, Timestamp};
use ironflowx_events::{Event, EventTables, EventsView, PageBudget};
use ironflowx_execution::{
    Definition, ExecutionTables, ExecutionView, Function, JournalBefore, JournalRow, ListedError,
    Origin, QueuedBecause, Recorded, RetryTarget, Run, RunError, RunSummary, Status, Step, StepRef,
};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, Type, ValueRef};
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use uuid::Uuid;

use crate::record::{Entries, FORMAT};

/// The read store failed.
#[derive(Debug)]
pub(crate) struct StoreError(rusqlite::Error);

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "read store: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

/// Private, so that `rusqlite` stays out of the public API.
fn store_err<T>(r: rusqlite::Result<T>) -> Result<T, StoreError> {
    r.map_err(StoreError)
}

/// The read store as event rules' queries see it.
pub(crate) struct ReadStore<'a>(pub(crate) &'a Connection);

/// D18: the SQLite conversions over `Timestamp`'s one `i64` encoding.
struct Millis(Timestamp);

impl ToSql for Millis {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.0.as_millis().into())
    }
}

impl FromSql for Millis {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        i64::column_result(value).map(|m| Self(Timestamp::from_millis(m)))
    }
}

/// A value stored as its text form: an event ID, an emitter or a content type.
struct Text<T>(T);

impl<T: std::str::FromStr<Err = ironflowx_core::ParseError>> FromSql for Text<T> {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value
            .as_str()?
            .parse()
            .map(Self)
            .map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}

/// `steps_by_deadline`: fire's and `next_deadline`'s step query reads the open steps with a
/// deadline in its order, `once` or not, so it reads no run without one. In `SCHEMA`, and made
/// again at open over a store whose index left out `once` steps ([`with_later_indexes`]).
macro_rules! steps_by_deadline {
    () => {
        "CREATE INDEX steps_by_deadline ON steps (deadline, run_id)
    WHERE deadline IS NOT NULL AND output IS NULL AND error_message IS NULL;"
    };
}

const SCHEMA: &str = concat!(
    "
CREATE TABLE events (
    sequence INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    data BLOB NOT NULL,
    metadata BLOB,
    version INTEGER NOT NULL,
    idempotency_key TEXT,
    time INTEGER NOT NULL,
    emitted_by TEXT NOT NULL,
    content_type TEXT
);
-- Not `idempotency`: every format-3 writer from before the relabel probes that at open, so it
-- rebuilds rather than reuse runs whose relabel mark it would ignore, and stops at the first kind
-- it cannot read. `meta` keeps its name, so that writer still sees a log shorter than the store
-- (D153).
CREATE TABLE event_idempotency (key TEXT PRIMARY KEY, event_id TEXT NOT NULL);
-- `journaled`: the applied position as of the last fold that kept the journal. A writer before
-- the journal advances `applied` alone, so the two disagree and the store is rebuilt (D143).
CREATE TABLE meta (applied INTEGER NOT NULL, env_id TEXT NOT NULL, token TEXT NOT NULL, format INTEGER NOT NULL, record_id TEXT, journaled INTEGER NOT NULL);
CREATE TABLE functions (
    name TEXT PRIMARY KEY,
    code TEXT NOT NULL,
    max_attempts INTEGER,
    first_delay_seconds INTEGER,
    max_delay_seconds INTEGER,
    put_at INTEGER NOT NULL,
    put_by TEXT NOT NULL,
    -- Its companion's (T13): a store without it does not prepare, and is rebuilt once.
    run_timeout_seconds INTEGER,
    step_timeout_seconds INTEGER
);
-- Named `triggers` before 0.6.0: every writer from v0.5.0 until this rename probes that name at
-- open, so it rebuilds a store this version wrote rather than reuse one whose 0.6 records it
-- would misread, and this version rebuilds a store such a writer made or folded into (D182).
CREATE TABLE function_triggers (
    function TEXT NOT NULL,
    event_name TEXT NOT NULL,
    PRIMARY KEY (function, event_name)
);
-- What an emit reads: the functions an event name triggers.
CREATE INDEX triggers_by_event ON function_triggers (event_name, function);
CREATE TABLE runs (
    id TEXT PRIMARY KEY,
    sequence INTEGER NOT NULL UNIQUE,
    function TEXT NOT NULL,
    code TEXT NOT NULL,
    status TEXT NOT NULL,
    -- One of the two: a started run's input, or the ID of the event that created it.
    input BLOB,
    event_id TEXT,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    due_at INTEGER,
    execution INTEGER NOT NULL,
    lease_until INTEGER,
    lease_seconds INTEGER NOT NULL,
    claimed_by TEXT,
    lost_leases INTEGER NOT NULL,
    steps INTEGER NOT NULL,
    step TEXT,
    output BLOB,
    error_code TEXT,
    error_message TEXT,
    ended_at INTEGER,
    -- The step a run's error names, added after the columns a store already had.
    error_step_position INTEGER,
    error_step_name TEXT,
    body_failures INTEGER NOT NULL DEFAULT 0,
    -- NULL after release or claim; 0 for a body retry; 1 or more for a step.
    retry_target INTEGER,
    fork_source TEXT,
    fork_step INTEGER,
    -- 1 from a relabel that ended the current execution to the next claim (O14).
    relabelled INTEGER NOT NULL DEFAULT 0,
    -- Its companion's (T6), fixed once set: a store without it does not prepare, and is rebuilt.
    deadline INTEGER,
    -- 1 from a step timeout that ended the current execution to the next claim (T15).
    timed_out INTEGER NOT NULL DEFAULT 0
);
-- Fire's query: the runs that have not ended, by deadline, then ID.
CREATE INDEX runs_by_deadline ON runs (deadline, id)
    WHERE deadline IS NOT NULL AND status IN ('queued', 'running');
-- The claim's query: a pair queued by due time, and running by lease deadline, which its two
-- running branches, before and past the open's protection, share.
CREATE INDEX runs_due ON runs (function, code, status, due_at, sequence);
CREATE INDEX runs_lapse ON runs (function, code, status, lease_until, sequence);
-- A list's filters, each read newest first.
CREATE INDEX runs_by_event ON runs (event_id, sequence);
CREATE INDEX runs_by_function ON runs (function, sequence);
CREATE INDEX runs_by_function_status ON runs (function, status, sequence);
CREATE INDEX runs_by_status ON runs (status, sequence);
-- A start's idempotency key and the run it created, for as long as the run lasts. Named
-- `start_keys` before run timeouts: every writer from before probes that name at open, so it
-- rebuilds a store this version wrote rather than create runs without their deadlines (D170).
CREATE TABLE run_start_keys (key TEXT PRIMARY KEY, run_id TEXT NOT NULL);
-- Named `carried_steps` before step timeouts: every writer from before probes that name at open,
-- so it rebuilds a store this version wrote rather than begin a step again keeping a deadline
-- another execution's begin set.
CREATE TABLE carried_step_origins (
    run_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    origin TEXT NOT NULL,
    PRIMARY KEY (run_id, position)
);
CREATE TABLE steps (
    run_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    once INTEGER NOT NULL,
    input BLOB,
    execution INTEGER NOT NULL,
    output BLOB,
    -- A final failure, the step's outcome, and the step its error names, as recorded.
    error_code TEXT,
    error_message TEXT,
    failures INTEGER NOT NULL DEFAULT 0,
    error_step_position INTEGER,
    error_step_name TEXT,
    -- A sleep's due time, which its companion sets after the begin (T13).
    sleep_until INTEGER,
    -- The deadline its latest begin set, which its companion sets after that begin (T13).
    deadline INTEGER,
    PRIMARY KEY (run_id, position)
);
",
    steps_by_deadline!(),
    "
-- Each run's journal entries (O1): its kind, and the fields of that kind the rows above do not
-- hold. A step's input and output stay in its row, a completed run's output in its run's.
CREATE TABLE journal (
    run_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    at INTEGER NOT NULL,
    by TEXT NOT NULL,
    kind TEXT NOT NULL,
    function TEXT,
    code TEXT,
    execution INTEGER,
    lease_until INTEGER,
    lost_leases INTEGER,
    position INTEGER,
    -- A queuing entry's due time; a `step_began`'s deadline.
    due_at INTEGER,
    error_code TEXT,
    error_message TEXT,
    error_step_position INTEGER,
    error_step_name TEXT,
    -- A relabel's label before (`code` holds the one after), and whether it ended an execution.
    from_code TEXT,
    ended INTEGER,
    PRIMARY KEY (run_id, number)
);
-- A journal entry's related run: the fork kept it out of `journal`'s columns; the relabel's columns
-- change them, and an older writer rebuilds rather than insert into them (D153). Named
-- `journal_links` before the sleep: every writer from before probes that name at open, so it
-- rebuilds a store this version wrote rather than read a sleep it does not know.
CREATE TABLE journal_related (
    run_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    related_run TEXT NOT NULL,
    PRIMARY KEY (run_id, number)
);
"
);

/// Opens `read.db` if it exists, has `meta`, agrees with the genesis record and is not
/// ahead of the log. Otherwise, or with `rebuild`, deletes it and creates an empty one at applied
/// position 0.
pub(crate) fn open(
    dir: &Path,
    env: EnvRef,
    watermark: u64,
    rebuild: bool,
) -> std::io::Result<Connection> {
    let path = dir.join("read.db");
    if !rebuild && let Some(conn) = existing(&path, env, watermark, TRIGGERS) {
        return with_later_indexes(conn).map_err(std::io::Error::other);
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut p = path.clone().into_os_string();
        p.push(suffix);
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    create(&path, env)
        .and_then(with_later_indexes)
        .map_err(std::io::Error::other)
}

/// The indexes added or changed after a store's tables were set: an existing store gains them at
/// open, with no rebuild. A list's filters by an event's name, and by a run's code label (D139);
/// `steps_by_deadline` with `once` steps, which a store #361 wrote left out (D178). Replacing that
/// one also clears each open step deadline whose execution ended, which #361 kept, so the store
/// matches a rebuild's: a step's still open, and a `once` step's a later begin failed with
/// `ironflowx.unknown_outcome`, open when its execution ended. Before the index, so an open that
/// fails between them clears again. Since D182, open rebuilds every store an earlier build from
/// v0.5.0 on wrote before this runs, so these meet only stores this version made.
fn with_later_indexes(conn: Connection) -> rusqlite::Result<Connection> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS events_by_name ON events (name, sequence);
         CREATE INDEX IF NOT EXISTS runs_by_code ON runs (code, sequence);
         CREATE INDEX IF NOT EXISTS runs_by_code_status ON runs (code, status, sequence);",
    )?;
    let made: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'steps_by_deadline'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let want = steps_by_deadline!().trim_end_matches(';');
    if made.as_deref() != Some(want) {
        conn.execute_batch(concat!(
            "UPDATE steps SET deadline = NULL WHERE output IS NULL AND error_message IS NULL
             AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.id = steps.run_id
                 AND r.status = 'running' AND r.execution = steps.execution)
             OR error_code = 'ironflowx.unknown_outcome';
             DROP INDEX IF EXISTS steps_by_deadline;",
            steps_by_deadline!()
        ))?;
    }
    Ok(conn)
}

fn create(path: &Path, env: EnvRef) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.execute_batch(SCHEMA)?;
    conn.execute(
        "INSERT INTO meta VALUES (0, ?1, ?2, ?3, NULL, 0)",
        params![env.id().to_string(), env.token().to_string(), FORMAT],
    )?;
    Ok(conn)
}

/// The applied position `read.db` records, if it is readable and its `meta` names this
/// environment and format. With an empty log, any recorded progress is evidence of loss.
pub(crate) fn recorded(dir: &Path, env: EnvRef, empty_log: bool) -> std::io::Result<Option<u64>> {
    let path = dir.join("read.db");
    if !path.try_exists()? {
        return Ok(None);
    }
    if empty_log {
        // Without a genesis there is no authoritative log to rebuild from. Never
        // interpret a failed metadata read as permission to replace this file.
        let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(std::io::Error::other)?;
        return applied(&conn).map(Some).map_err(std::io::Error::other);
    }
    Ok(Connection::open(&path)
        .ok()
        .and_then(|conn| ours(&conn, env)))
}

fn ours(conn: &Connection, env: EnvRef) -> Option<u64> {
    let (applied, id, token, format): (u64, String, String, u16) = conn
        .query_row("SELECT applied, env_id, token, format FROM meta", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .ok()?;
    let ours = id == env.id().to_string() && token == env.token().to_string() && format == FORMAT;
    ours.then_some(applied)
}

/// The table of each function's triggers, which `existing` probes by this name. Every writer from
/// v0.5.0 to the one before this rename called it `triggers` and probed that; the newest of them
/// opens as this one does otherwise, so `existing` with `"triggers"` is its decision (D182).
pub(crate) const TRIGGERS: &str = "function_triggers";

/// The store at `path`, if `meta` agrees and every table this version reads prepares, the
/// triggers' as the table `triggers` names; none, to be rebuilt, otherwise.
pub(crate) fn existing(
    path: &Path,
    env: EnvRef,
    watermark: u64,
    triggers: &str,
) -> Option<Connection> {
    if !path.exists() {
        return None;
    }
    let conn = Connection::open(path).ok()?;
    let agrees = ours(&conn, env).is_some_and(|applied| applied <= watermark);
    // `meta` can agree while the tables are damaged, and replay may touch none of them.
    let intact = || -> rusqlite::Result<bool> {
        conn.prepare(&format!("SELECT {EVENT_COLUMNS} LIMIT 0"))?;
        conn.prepare("SELECT key, event_id FROM event_idempotency LIMIT 0")?;
        conn.prepare(&format!("SELECT {FUNCTION_COLUMNS} LIMIT 0"))?;
        conn.prepare(&format!(
            "SELECT function, event_name FROM {triggers} LIMIT 0"
        ))?;
        conn.prepare(&format!("SELECT {RUN_COLUMNS} LIMIT 0"))?;
        // `run_id` too, which the step lookup reads beside the columns it returns.
        conn.prepare(&format!("SELECT run_id, {STEP_COLUMNS} LIMIT 0"))?;
        conn.prepare("SELECT run_id, position, origin FROM carried_step_origins LIMIT 0")?;
        conn.prepare("SELECT key, run_id FROM run_start_keys LIMIT 0")?;
        // A store from before 0.5 lacks the journal: rebuilt, it gains every run's (O19). So is
        // one a writer before the journal has folded into since (D143).
        conn.prepare(&format!("SELECT run_id, {JOURNAL_COLUMNS} LIMIT 0"))?;
        let journaled: bool =
            conn.query_row("SELECT journaled = applied FROM meta", [], |r| r.get(0))?;
        if !journaled {
            return Ok(false);
        }
        let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        Ok(check == "ok")
    };
    (agrees && intact().unwrap_or(false)).then_some(conn)
}

/// The ID of the last applied record, as stored; none while only the genesis record is (D117).
pub(crate) fn last_record(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT record_id FROM meta", [], |r| r.get(0))
}

pub(crate) fn applied(conn: &Connection) -> rusqlite::Result<u64> {
    conn.query_row("SELECT applied FROM meta", [], |r| r.get(0))
}

/// Folds the record at `position` and advances the applied position past it, with the record's
/// ID, in one transaction. A record below the applied position is skipped (LED-12). The genesis
/// record has no ID and no entries: `None`; any other comes with its ID and emitter. `recovering`
/// when open folds it, for the crash test's fault points.
pub(crate) fn apply(
    conn: &mut Connection,
    position: u64,
    record: Option<(Uuid, &Entries, &Emitter)>,
    #[cfg_attr(not(feature = "__fault-points"), allow(unused_variables))] recovering: bool,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    if position < applied(&tx)? {
        return Ok(());
    }
    if let Some((_, entries, emitted_by)) = record {
        ironflowx_events::fold(&mut Tables(&tx), &entries.record, emitted_by)?;
        ironflowx_execution::fold(
            &mut Tables(&tx),
            &entries.execution,
            entries.record.time,
            emitted_by,
        )?;
        #[cfg(feature = "__fault-points")]
        ironflowx_core::reach_fault_point(if recovering {
            ironflowx_core::FaultPoint::DuringOpen
        } else {
            ironflowx_core::FaultPoint::MidFold
        });
    }
    tx.execute(
        "UPDATE meta SET applied = ?1, record_id = ?2, journaled = ?1",
        params![position + 1, record.map(|(id, ..)| id.to_string())],
    )?;
    tx.commit()
}

struct Tables<'a>(&'a Transaction<'a>);

impl Tables<'_> {
    /// The run's execution ends, in any way: its open step's deadline stops counting (D175), so
    /// it leaves `steps_by_deadline` and no read passes over it (D178). By key: the run's last
    /// step, while it is open; the next execution's begin and its companion set a new one.
    fn end_execution(&self, run: RunId) -> rusqlite::Result<()> {
        self.0.execute(END_EXECUTION, [run.to_string()])?;
        Ok(())
    }
}

impl EventTables for Tables<'_> {
    type Error = rusqlite::Error;

    fn insert(&mut self, e: Event) -> rusqlite::Result<()> {
        let id = e.id.to_string();
        self.0.execute(
            "INSERT INTO events VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                e.sequence,
                id,
                e.name,
                e.data,
                e.metadata,
                e.version,
                e.idempotency_key,
                Millis(e.time),
                e.emitted_by.to_string(),
                e.content_type.map(ContentType::as_str)
            ],
        )?;
        if let Some(key) = &e.idempotency_key {
            self.0.execute(
                "INSERT INTO event_idempotency VALUES (?1, ?2)",
                params![key, id],
            )?;
        }
        Ok(())
    }
}

const EVENT_COLUMNS: &str = "sequence, id, name, data, metadata, version, idempotency_key, time, emitted_by, content_type \
     FROM events";

fn row_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<Event> {
    Ok(Event {
        sequence: r.get(0)?,
        id: r.get::<_, Text<EventId>>(1)?.0,
        name: r.get(2)?,
        data: r.get(3)?,
        metadata: r.get(4)?,
        version: r.get(5)?,
        idempotency_key: r.get(6)?,
        time: r.get::<_, Millis>(7)?.0,
        emitted_by: r.get::<_, Text<Emitter>>(8)?.0,
        content_type: r.get::<_, Option<Text<ContentType>>>(9)?.map(|t| t.0),
    })
}

impl EventsView for ReadStore<'_> {
    type Error = StoreError;

    fn event_by_key(&self, key: &str) -> Result<Option<EventId>, StoreError> {
        let sql = "SELECT event_id FROM event_idempotency WHERE key = ?1";
        let id = self
            .0
            .query_row(sql, [key], |r| r.get::<_, Text<EventId>>(0))
            .optional();
        store_err(id).map(|id| id.map(|id| id.0))
    }

    fn last_sequence(&self) -> Result<u64, StoreError> {
        let sql = "SELECT COALESCE(MAX(sequence), 0) FROM events";
        store_err(self.0.query_row(sql, [], |r| r.get(0)))
    }

    fn event(&self, id: EventId) -> Result<Option<Event>, StoreError> {
        let sql = format!("SELECT {EVENT_COLUMNS} WHERE id = ?1");
        store_err(
            self.0
                .query_row(&sql, [id.to_string()], row_event)
                .optional(),
        )
    }

    fn events_before(
        &self,
        before: Option<u64>,
        name: Option<&str>,
        budget: &mut PageBudget,
    ) -> Result<Vec<Event>, StoreError> {
        // A cursor past every sequence lists from the newest.
        let before = before.map_or(i64::MAX, |b| i64::try_from(b).unwrap_or(i64::MAX));
        store_err((|| {
            // SQLite takes a blob's length from its row's header, so of the event that ends the
            // page it reads none of the overflow pages.
            let only_name = if name.is_some() { " AND name = ?2" } else { "" };
            let sql = format!(
                "SELECT sequence, length(data) + ifnull(length(metadata), 0) FROM events
                 WHERE sequence < ?1{only_name} ORDER BY sequence DESC"
            );
            let mut sizes = self.0.prepare(&sql)?;
            let sql = format!("SELECT {EVENT_COLUMNS} WHERE sequence = ?1");
            let mut event = self.0.prepare(&sql)?;
            let mut events = Vec::new();
            // Both statements read one snapshot, the open query's.
            let mut rows = match name {
                Some(name) => sizes.query(params![before, name])?,
                None => sizes.query([before])?,
            };
            while let Some(row) = rows.next()? {
                if !budget.take(row.get(1)?) {
                    break;
                }
                events.push(event.query_row([row.get::<_, u64>(0)?], row_event)?);
            }
            Ok(events)
        })())
    }
}

/// One row changed, or the fold of an entry met a state it does not follow from.
fn one(changed: usize) -> rusqlite::Result<()> {
    match changed {
        1 => Ok(()),
        _ => Err(rusqlite::Error::QueryReturnedNoRows),
    }
}

impl ExecutionTables for Tables<'_> {
    type Error = rusqlite::Error;

    fn put_function(&mut self, f: &Function) -> rusqlite::Result<()> {
        let d = &f.definition;
        self.0.execute(
            "INSERT OR REPLACE INTO functions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                d.name,
                d.code,
                d.max_attempts,
                d.first_delay_seconds,
                d.max_delay_seconds,
                Millis(f.put_at),
                f.put_by.to_string(),
                d.run_timeout_seconds,
                d.step_timeout_seconds
            ],
        )?;
        self.0.execute(
            "DELETE FROM function_triggers WHERE function = ?1",
            [&d.name],
        )?;
        for trigger in &d.triggers {
            self.0.execute(
                "INSERT INTO function_triggers VALUES (?1, ?2)",
                params![d.name, trigger],
            )?;
        }
        Ok(())
    }

    fn create_fork(
        &mut self,
        fork: &ironflowx_execution::RunForked,
        time: Timestamp,
        by: &Emitter,
    ) -> rusqlite::Result<()> {
        let ironflowx_execution::RunForked {
            run,
            sequence,
            function,
            code,
            source,
            ..
        } = fork;

        one(self.0.execute("INSERT INTO runs
            (id,sequence,function,code,status,input,event_id,created_at,created_by,due_at,
             execution,lease_seconds,lost_leases,steps,fork_source,fork_step)
            SELECT ?1,?2,?3,?4,'queued',input,event_id,?5,?6,?5,0,0,0,?7-1,id,?7 FROM runs WHERE id=?8",
            params![run.to_string(), sequence, function, code, Millis(time), by.to_string(), source.step, source.run_id.to_string()])?)
    }

    fn carry_step(&mut self, run: RunId, position: u32, origin: RunId) -> rusqlite::Result<()> {
        one(self.0.execute(
            "INSERT INTO carried_step_origins (run_id,position,origin) VALUES (?1,?2,?3)",
            params![run.to_string(), position, origin.to_string()],
        )?)
    }

    fn create_run(&mut self, r: &Run) -> rusqlite::Result<()> {
        self.0.execute(
            &format!("INSERT INTO runs ({RUN_FIELDS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30)"),
            params![
                r.id.to_string(),
                r.sequence,
                r.function,
                r.code,
                r.status.as_str(),
                match &r.origin {
                    Origin::Input(input) => Some(input),
                    Origin::Event(_) => None,
                },
                match r.origin {
                    Origin::Event(id) => Some(id.to_string()),
                    Origin::Input(_) => None,
                },
                Millis(r.created_at),
                r.created_by.to_string(),
                r.due_at.map(Millis),
                r.execution,
                r.lease_until.map(Millis),
                r.lease_seconds,
                r.claimed_by.as_ref().map(ToString::to_string),
                r.lost_leases,
                r.steps,
                r.step,
                r.output,
                r.error.as_ref().and_then(|e| e.code.as_ref()),
                r.error.as_ref().map(|e| &e.message),
                r.ended_at.map(Millis),
                r.error.as_ref().and_then(|e| e.step.as_ref()).map(|s| s.position),
                r.error.as_ref().and_then(|e| e.step.as_ref()).map(|s| &s.name),
                r.body_failures,
                r.retry.map(|target| match target {
                    RetryTarget::Body => 0,
                    RetryTarget::Step(position) => position,
                }),
                r.forked_from.map(|f| f.run_id.to_string()),
                r.forked_from.map(|f| f.step),
                r.relabelled,
                r.deadline.map(Millis),
                r.timed_out,
            ],
        )?;
        Ok(())
    }

    fn claim(
        &mut self,
        run: RunId,
        execution: u32,
        lease_until: Timestamp,
        lease_seconds: u32,
        by: &Emitter,
    ) -> rusqlite::Result<()> {
        // A claim that takes a running run ends the execution that held it.
        self.end_execution(run)?;
        one(self.0.execute(
            "UPDATE runs SET status = 'running', execution = ?2, lease_until = ?3,
             lease_seconds = ?4, claimed_by = ?5, due_at = NULL, retry_target = NULL,
             relabelled = 0, timed_out = 0 WHERE id = ?1",
            params![
                run.to_string(),
                execution,
                Millis(lease_until),
                lease_seconds,
                by.to_string()
            ],
        )?)
    }

    fn renew(&mut self, run: RunId, lease_until: Timestamp) -> rusqlite::Result<()> {
        one(self.0.execute(
            "UPDATE runs SET lease_until = ?2 WHERE id = ?1 AND status = 'running'",
            params![run.to_string(), Millis(lease_until)],
        )?)
    }

    fn lose_lease(&mut self, run: RunId, lost_leases: u32) -> rusqlite::Result<()> {
        one(self.0.execute(
            "UPDATE runs SET lost_leases = ?2 WHERE id = ?1 AND status = 'running'",
            params![run.to_string(), lost_leases],
        )?)
    }

    fn release(&mut self, run: RunId, at: Timestamp) -> rusqlite::Result<()> {
        self.end_execution(run)?;
        one(self.0.execute(
            "UPDATE runs SET status = 'queued', due_at = ?2, lease_until = NULL
             WHERE id = ?1 AND status = 'running'",
            params![run.to_string(), Millis(at)],
        )?)
    }

    fn sleep(&mut self, run: RunId, position: u32, due_at: Timestamp) -> rusqlite::Result<()> {
        let id = run.to_string();
        // The run first, only while its step is open and not a sleep yet, so a refusal changes
        // nothing; then that step, by its primary key.
        one(self.0.execute(
            "UPDATE runs SET status = 'queued', due_at = ?3, lease_until = NULL
             WHERE id = ?1 AND status = 'running' AND EXISTS (SELECT 1 FROM steps
             WHERE run_id = ?1 AND position = ?2 AND output IS NULL AND error_message IS NULL
             AND sleep_until IS NULL)",
            params![id, position, Millis(due_at)],
        )?)?;
        one(self.0.execute(
            "UPDATE steps SET sleep_until = ?3 WHERE run_id = ?1 AND position = ?2",
            params![id, position, Millis(due_at)],
        )?)
    }

    fn begin_step(&mut self, run: RunId, s: &Step) -> rusqlite::Result<()> {
        let id = run.to_string();
        // Begun again: only the execution changes, with no deadline until its companion sets
        // one, only while the step is open, and only under its name, which the run's open step
        // then keeps. A step the run counts is never inserted, so a missing counted step stays
        // the store's error (#309).
        one(self.0.execute(
            "INSERT INTO steps (run_id, position, name, once, input, execution)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6
             WHERE ?2 > (SELECT steps FROM runs WHERE id = ?1)
                OR EXISTS (SELECT 1 FROM steps WHERE run_id = ?1 AND position = ?2)
             ON CONFLICT (run_id, position) DO UPDATE SET execution = excluded.execution,
             deadline = NULL
             WHERE output IS NULL AND error_message IS NULL AND name = excluded.name",
            params![id, s.position, s.name, s.once, s.input, s.execution],
        )?)?;
        one(self.0.execute(
            "UPDATE runs SET steps = ?2, step = ?3 WHERE id = ?1",
            params![id, s.position, s.name],
        )?)
    }

    fn complete_step(&mut self, run: RunId, position: u32, output: &[u8]) -> rusqlite::Result<()> {
        let id = run.to_string();
        one(self.0.execute(
            "UPDATE steps SET output = ?3 WHERE run_id = ?1 AND position = ?2 AND output IS NULL
             AND error_message IS NULL",
            params![id, position, output],
        )?)?;
        one(self.0.execute(
            "UPDATE runs SET step = NULL, lost_leases = 0 WHERE id = ?1",
            [id],
        )?)
    }

    fn fail_step(
        &mut self,
        run: RunId,
        position: u32,
        error: &RunError,
        counts: bool,
    ) -> rusqlite::Result<()> {
        let id = run.to_string();
        let step = error.step.as_ref();
        one(self.0.execute(
            "UPDATE steps SET error_code = ?3, error_message = ?4, failures = failures + ?5,
             error_step_position = ?6, error_step_name = ?7
             WHERE run_id = ?1 AND position = ?2 AND output IS NULL AND error_message IS NULL",
            params![
                id,
                position,
                error.code,
                error.message,
                counts,
                step.map(|s| s.position),
                step.map(|s| &s.name)
            ],
        )?)?;
        one(self.0.execute(
            "UPDATE runs SET step = NULL, lost_leases = 0, error_code = ?2, error_message = ?3,
             error_step_position = ?4, error_step_name = ?5 WHERE id = ?1",
            params![
                id,
                error.code,
                error.message,
                step.map(|s| s.position),
                step.map(|s| &s.name)
            ],
        )?)
    }

    fn retry(
        &mut self,
        run: RunId,
        error: &RunError,
        due_at: Timestamp,
        target: RetryTarget,
    ) -> rusqlite::Result<()> {
        self.end_execution(run)?;
        let id = run.to_string();
        // At most one row by each primary key: the run, and for a step retry, its open step.
        let position = match target {
            RetryTarget::Body => 0,
            RetryTarget::Step(position) => {
                one(self.0.execute(RETRY_STEP, params![id, position])?)?;
                position
            }
        };
        let step = error.step.as_ref();
        one(self.0.execute(
            RETRY_RUN,
            params![
                id,
                Millis(due_at),
                position,
                target == RetryTarget::Body,
                error.code,
                error.message,
                step.map(|s| s.position),
                step.map(|s| &s.name),
            ],
        )?)
    }

    fn terminal_failure_reported(&mut self, run: RunId, body: bool) -> rusqlite::Result<()> {
        // One row by the run's primary key.
        one(self
            .0
            .execute(RECORD_TERMINAL_REPORT, params![run.to_string(), body])?)
    }

    fn complete_run(&mut self, run: RunId, output: &[u8], at: Timestamp) -> rusqlite::Result<()> {
        one(self.0.execute(
            "UPDATE runs SET status = 'completed', output = ?2, ended_at = ?3, lease_until = NULL
             WHERE id = ?1",
            params![run.to_string(), output, Millis(at)],
        )?)
    }

    fn fail_run(&mut self, run: RunId, error: &RunError, at: Timestamp) -> rusqlite::Result<()> {
        self.end_execution(run)?;
        one(self.0.execute(
            "UPDATE runs SET status = 'failed', error_code = ?2, error_message = ?3, ended_at = ?4,
             lease_until = NULL, error_step_position = ?5, error_step_name = ?6, due_at = NULL,
             retry_target = NULL WHERE id = ?1 AND status IN ('queued', 'running')",
            params![
                run.to_string(),
                error.code,
                error.message,
                Millis(at),
                error.step.as_ref().map(|s| s.position),
                error.step.as_ref().map(|s| &s.name)
            ],
        )?)
    }

    fn relabel(
        &mut self,
        run: RunId,
        code: &str,
        ended: Option<Timestamp>,
    ) -> rusqlite::Result<()> {
        let id = run.to_string();
        if ended.is_some() {
            self.end_execution(run)?;
        }
        one(match ended {
            Some(at) => self.0.execute(
                "UPDATE runs SET code = ?2, lost_leases = 0, status = 'queued', due_at = ?3,
                 lease_until = NULL, relabelled = 1 WHERE id = ?1 AND status = 'running'",
                params![id, code, Millis(at)],
            )?,
            None => self.0.execute(
                "UPDATE runs SET code = ?2, lost_leases = 0 WHERE id = ?1",
                params![id, code],
            )?,
        })
    }

    fn set_run_timeout(&mut self, function: &str, seconds: u32) -> rusqlite::Result<()> {
        one(self.0.execute(
            "UPDATE functions SET run_timeout_seconds = ?2 WHERE name = ?1",
            params![function, seconds],
        )?)
    }

    fn set_step_timeout(&mut self, function: &str, seconds: u32) -> rusqlite::Result<()> {
        one(self.0.execute(
            "UPDATE functions SET step_timeout_seconds = ?2 WHERE name = ?1",
            params![function, seconds],
        )?)
    }

    fn set_step_deadline(
        &mut self,
        run: RunId,
        position: u32,
        deadline: Timestamp,
    ) -> rusqlite::Result<()> {
        // One row by the step's primary key, while its run runs it as its last step.
        one(self.0.execute(
            "UPDATE steps SET deadline = ?3 WHERE run_id = ?1 AND position = ?2
             AND output IS NULL AND error_message IS NULL AND deadline IS NULL
             AND EXISTS (SELECT 1 FROM runs r WHERE r.id = ?1 AND r.status = 'running'
             AND r.steps = ?2 AND r.execution = steps.execution)",
            params![run.to_string(), position, Millis(deadline)],
        )?)
    }

    fn time_out(&mut self, run: RunId) -> rusqlite::Result<()> {
        one(self.0.execute(
            "UPDATE runs SET timed_out = 1 WHERE id = ?1 AND status = 'queued'",
            [run.to_string()],
        )?)
    }

    fn set_deadline(&mut self, run: RunId, deadline: Timestamp) -> rusqlite::Result<()> {
        one(self.0.execute(
            "UPDATE runs SET deadline = ?2 WHERE id = ?1 AND status = 'queued' AND deadline IS NULL",
            params![run.to_string(), Millis(deadline)],
        )?)
    }

    fn start_key(&mut self, key: &str, run: RunId) -> rusqlite::Result<()> {
        self.0.execute(
            "INSERT INTO run_start_keys VALUES (?1, ?2)",
            params![key, run.to_string()],
        )?;
        Ok(())
    }
    fn journal(
        &mut self,
        run: RunId,
        at: Timestamp,
        by: &Emitter,
        entry: &Recorded,
    ) -> rusqlite::Result<()> {
        let related = match entry {
            Recorded::ForkTo { run, .. } => Some(*run),
            Recorded::ForkFrom { source, .. } => Some(source.run_id),
            Recorded::Carried { origin, .. } => Some(*origin),
            _ => None,
        };
        let (kind, function, code, execution, lease_until, lost_leases, position, due_at, error) =
            match entry {
                Recorded::ForkTo { step, .. } => (
                    "fork_to",
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(*step),
                    None,
                    None,
                ),
                Recorded::ForkFrom { code, source } => (
                    "fork_from",
                    None,
                    Some(code),
                    None,
                    None,
                    None,
                    Some(source.step),
                    None,
                    None,
                ),
                Recorded::Carried { position, .. } => (
                    "carried",
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(*position),
                    None,
                    None,
                ),
                Recorded::Created { function, code } => (
                    "created",
                    Some(function),
                    Some(code),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                Recorded::Claimed {
                    execution,
                    lease_until,
                    lost_leases,
                } => {
                    let lease = Some(Millis(*lease_until));
                    let lost = *lost_leases;
                    (
                        "claimed",
                        None,
                        None,
                        Some(*execution),
                        lease,
                        lost,
                        None,
                        None,
                        None,
                    )
                }
                Recorded::Released => ("released", None, None, None, None, None, None, None, None),
                // A sleep's release, told apart by its due time.
                Recorded::Slept { due_at } => {
                    let due_at = Some(Millis(*due_at));
                    ("released", None, None, None, None, None, None, due_at, None)
                }
                Recorded::StepBegan { position, deadline } => (
                    "step_began",
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(*position),
                    deadline.map(Millis),
                    None,
                ),
                Recorded::StepCompleted { position } => {
                    let position = Some(*position);
                    (
                        "step_completed",
                        None,
                        None,
                        None,
                        None,
                        None,
                        position,
                        None,
                        None,
                    )
                }
                Recorded::StepFailed {
                    position,
                    error,
                    due_at,
                } => {
                    let (position, due_at) = (Some(*position), due_at.map(Millis));
                    (
                        "step_failed",
                        None,
                        None,
                        None,
                        None,
                        None,
                        position,
                        due_at,
                        Some(error),
                    )
                }
                Recorded::BodyFailed { error, due_at } => {
                    let due_at = Some(Millis(*due_at));
                    (
                        "body_failed",
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        due_at,
                        Some(error),
                    )
                }
                Recorded::Relabelled { to, .. } => (
                    "relabelled",
                    None,
                    Some(to),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                ),
                Recorded::Completed => {
                    ("completed", None, None, None, None, None, None, None, None)
                }
                Recorded::Failed { error, lost_leases } => {
                    let lost = *lost_leases;
                    (
                        "failed",
                        None,
                        None,
                        None,
                        None,
                        lost,
                        None,
                        None,
                        Some(error),
                    )
                }
            };
        let (from_code, ended) = match entry {
            Recorded::Relabelled { from, ended, .. } => (Some(from), Some(*ended)),
            _ => (None, None),
        };
        let step = error.and_then(|e| e.step.as_ref());
        let number: u32 = self.0.query_row(
            "INSERT INTO journal VALUES (?1,
             (SELECT COALESCE(MAX(number), 0) + 1 FROM journal WHERE run_id = ?1),
             ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17) RETURNING number",
            params![
                run.to_string(),
                Millis(at),
                by.to_string(),
                kind,
                function,
                code,
                execution,
                lease_until,
                lost_leases,
                position,
                due_at,
                error.map(|e| &e.code),
                error.map(|e| &e.message),
                step.map(|s| s.position),
                step.map(|s| &s.name),
                from_code,
                ended,
            ],
            |row| row.get(0),
        )?;
        if let Some(related) = related {
            self.0.execute(
                "INSERT INTO journal_related VALUES (?1, ?2, ?3)",
                params![run.to_string(), number, related.to_string()],
            )?;
        }
        Ok(())
    }
}

const END_EXECUTION: &str = "UPDATE steps SET deadline = NULL WHERE run_id = ?1
    AND position = (SELECT steps FROM runs WHERE id = ?1)
    AND output IS NULL AND error_message IS NULL";
const RETRY_STEP: &str = "UPDATE steps SET failures = failures + 1 WHERE run_id = ?1
    AND position = ?2 AND output IS NULL AND error_message IS NULL";
const RETRY_RUN: &str = "UPDATE runs SET status = 'queued', due_at = ?2, lease_until = NULL,
    retry_target = ?3, body_failures = body_failures + ?4, lost_leases = 0, error_code = ?5,
    error_message = ?6, error_step_position = ?7, error_step_name = ?8
    WHERE id = ?1 AND status = 'running'";
const RECORD_TERMINAL_REPORT: &str = "UPDATE runs SET body_failures = body_failures + ?2,
    lost_leases = 0 WHERE id = ?1 AND status = 'running'";

/// The longest lease, in milliseconds: past an open by that much, no lease is protected by it.
fn longest_lease() -> i64 {
    i64::from(ironflowx_execution::MAX_LEASE_SECONDS) * 1_000
}

/// When a running run may be taken by a ledger opened at the parameter `opened`: the later of its
/// deadline and the open's time plus its lease's length, that sum saturating as a deadline does,
/// so SQLite never makes it a REAL.
fn may_take(opened: &str) -> String {
    format!(
        "MAX(lease_until, MIN({opened}, 9223372036854775807 - lease_seconds * 1000) \
         + lease_seconds * 1000)"
    )
}

/// The due expression and filter for each indexed range of a pair's runs. A running run is
/// due at the later of its lease deadline and its protection until open plus lease length.
/// Deadlines at or past the cutoff already hold that later time. With `now`, the range only
/// has due rows, and the index read near the open caps its deadline at both bounds.
fn due_ranges(opened: &str, cutoff: &str, now: Option<&str>) -> [(String, String); 3] {
    let protected = may_take(opened);
    let reached = |due: &str| now.map_or_else(String::new, |now| format!(" AND {due} <= {now}"));
    let near = match now {
        Some(now) => format!("lease_until <= MIN({now}, {cutoff} - 1)"),
        None => format!("lease_until < {cutoff}"),
    };
    let protected_filter = format!("status = 'running' AND {near}{}", reached(&protected));
    [
        (
            "due_at".into(),
            format!("status = 'queued'{}", reached("due_at")),
        ),
        (
            "lease_until".into(),
            format!(
                "status = 'running' AND lease_until >= {cutoff}{}",
                reached("lease_until")
            ),
        ),
        (protected, protected_filter),
    ]
}

/// The claim's query of `pairs` pairs. ?1 is the time, ?2 how many to skip, ?3 one more, ?4 the
/// open's time, ?5 the cutoff (the open's time plus the longest lease), and the pairs take ?6 on.
/// The queued and at-or-past-cutoff ranges read only as far as the claim can go, in index order.
/// The range before the cutoff sorts the due rows it reads. `due` follows `row_run`'s columns.
pub(crate) fn claim_sql(pairs: usize) -> String {
    let ranges = due_ranges("?4", "?5", Some("?1"));
    let branches: Vec<_> = (0..pairs)
        .flat_map(|i| {
            let (name, code) = (2 * i + 6, 2 * i + 7);
            ranges.iter().map(move |(due, filter)| {
                format!(
                    "SELECT * FROM (SELECT {RUN_FIELDS}, {due} AS due FROM runs
                 WHERE function = ?{name} AND code = ?{code} AND {filter}
                 ORDER BY {due}, sequence LIMIT ?3)"
                )
            })
        })
        .collect();
    format!(
        "SELECT * FROM ({}) ORDER BY due, sequence LIMIT 1 OFFSET ?2",
        branches.join(" UNION ALL ")
    )
}

/// The waiting claim's query of `pairs` pairs. ?1 is the open's time, ?2 that time plus the
/// longest lease, and the pairs take ?3 on. Two indexed MINs per pair find the earliest queued
/// and at-or-past-cutoff times. Only deadlines before the cutoff are read one by one.
pub(crate) fn earliest_due_sql(pairs: usize) -> String {
    let ranges = due_ranges("?1", "?2", None);
    let branches: Vec<_> = (0..pairs)
        .flat_map(|i| {
            let (name, code) = (2 * i + 3, 2 * i + 4);
            ranges.iter().map(move |(due, filter)| {
                format!(
                    "SELECT MIN({due}) AS d FROM runs
                 WHERE function = ?{name} AND code = ?{code} AND {filter}"
                )
            })
        })
        .collect();
    format!("SELECT MIN(d) FROM ({})", branches.join(" UNION ALL "))
}

const FUNCTION_COLUMNS: &str = "name, code, max_attempts, first_delay_seconds, \
    max_delay_seconds, put_at, put_by, run_timeout_seconds, step_timeout_seconds FROM functions";

const RUN_FIELDS: &str = "id, sequence, function, code, status, input, event_id, created_at, \
    created_by, due_at, execution, lease_until, lease_seconds, claimed_by, lost_leases, steps, step, \
    output, error_code, error_message, ended_at, error_step_position, error_step_name, body_failures, retry_target, fork_source, fork_step, \
    relabelled, deadline, timed_out";

const RUN_COLUMNS: &str = "id, sequence, function, code, status, input, event_id, created_at, \
    created_by, due_at, execution, lease_until, lease_seconds, claimed_by, lost_leases, steps, step, \
    output, error_code, error_message, ended_at, error_step_position, error_step_name, body_failures, retry_target, fork_source, fork_step, \
    relabelled, deadline, timed_out FROM runs";

/// A list's query: the runs that match each filter that is set, below `:before` if it is,
/// newest first, `:limit` of them. It reads through one index, of its most selective filters: an
/// event ID's; else a function's, with its status if one is set; else a code label's, with its
/// status if one is set; else a status's. A unary `+` keeps
/// SQLite from reading through another, which on a status most runs share reads nearly all of
/// them. No filter: the sequence's own index.
pub(crate) fn runs_sql(
    function: bool,
    code: bool,
    status: bool,
    event: bool,
    before: bool,
) -> String {
    let mut sql = format!("SELECT {SUMMARY_COLUMNS} WHERE 1");
    // Which filters the index takes: an event ID alone, else a function or else a code label, each
    // with a status.
    let indexed = |column| match column {
        "event_id" => true,
        "code" => !event && !function,
        _ => !event,
    };
    for (set, column) in [
        (event, "event_id"),
        (function, "function"),
        (code, "code"),
        (status, "status"),
    ] {
        if set {
            let plus = if indexed(column) { "" } else { "+" };
            sql.push_str(&format!(" AND {plus}{column} = :{column}"));
        }
    }
    if before {
        sql.push_str(" AND sequence < :before");
    }
    sql.push_str(" ORDER BY sequence DESC LIMIT :limit");
    sql
}

/// A run's columns as a list reads them: no input or output, and of its origin only the event's
/// ID and whether it has an input, so a row with both or neither still does not read.
const SUMMARY_COLUMNS: &str = "id, sequence, function, code, status, input IS NOT NULL, event_id, \
    created_at, created_by, due_at, execution, lease_until, lost_leases, steps, step, error_code, \
    ended_at, error_step_position, error_step_name, error_message IS NOT NULL, body_failures \
    FROM runs";

const JOURNAL_COLUMNS: &str = "number, at, by, kind, function, code, execution, lease_until, \
     lost_leases, position, due_at, error_code, error_message, error_step_position, \
     error_step_name, (SELECT related_run FROM journal_related l WHERE l.run_id=journal.run_id \
     AND l.number=journal.number), from_code, ended FROM journal";

/// Each journal row a page may read: its number, whether it is a claim, and its payload in bytes,
/// as `JournalEntry::payload_bytes` counts it, from lengths alone.
const JOURNAL_SIZES: &str = "SELECT j.number, j.kind = 'claimed', CASE j.kind
    WHEN 'created' THEN ifnull(length(r.input), 0)
    WHEN 'fork_from' THEN ifnull(length(r.input), 0)
    WHEN 'carried' THEN ifnull(length(c.input), 0) + ifnull(length(c.output), 0)
        + ifnull(length(CAST(c.error_code AS BLOB)), 0)
        + ifnull(length(CAST(c.error_message AS BLOB)), 0)
    WHEN 'step_began' THEN ifnull(length(s.input), 0)
    WHEN 'step_completed' THEN ifnull(length(s.output), 0)
    WHEN 'completed' THEN ifnull(length(r.output), 0)
    WHEN 'claimed' THEN 0 WHEN 'released' THEN 0 WHEN 'fork_to' THEN 0 WHEN 'relabelled' THEN 0
    ELSE ifnull(length(CAST(j.error_code AS BLOB)), 0)
        + ifnull(length(CAST(j.error_message AS BLOB)), 0) END
    FROM journal j LEFT JOIN runs r ON r.id = j.run_id
    LEFT JOIN steps s ON s.run_id = j.run_id AND s.position = j.position
    LEFT JOIN journal_related l ON l.run_id = j.run_id AND l.number = j.number AND j.kind = 'carried'
    LEFT JOIN steps c ON c.run_id = l.related_run AND c.position = j.position
    WHERE j.run_id = ?1 AND j.number > ?2 AND (?3 IS NULL OR j.kind = 'claimed'
        OR j.position = ?3 AND j.kind NOT IN ('fork_to', 'fork_from'))
    ORDER BY j.number";

fn row_journal(r: &rusqlite::Row<'_>) -> rusqlite::Result<JournalRow> {
    let kind: String = r.get(3)?;
    let error = || -> rusqlite::Result<RunError> {
        let (code, message) = error_text(r, 11, 12)?.ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(12, "error_message".into(), Type::Null)
        })?;
        Ok(RunError {
            code,
            message,
            step: step_ref(r, 13)?,
        })
    };
    let time = |i| r.get::<_, Millis>(i).map(|m| m.0);
    let recorded = match kind.as_str() {
        "fork_to" => Recorded::ForkTo {
            run: r.get::<_, Text<RunId>>(15)?.0,
            step: r.get(9)?,
        },
        "fork_from" => Recorded::ForkFrom {
            code: r.get(5)?,
            source: ironflowx_execution::ForkSource {
                run_id: r.get::<_, Text<RunId>>(15)?.0,
                step: r.get(9)?,
            },
        },
        "carried" => Recorded::Carried {
            position: r.get(9)?,
            origin: r.get::<_, Text<RunId>>(15)?.0,
        },
        "created" => Recorded::Created {
            function: r.get(4)?,
            code: r.get(5)?,
        },
        "claimed" => Recorded::Claimed {
            execution: r.get(6)?,
            lease_until: time(7)?,
            lost_leases: r.get(8)?,
        },
        "released" => match r.get::<_, Option<Millis>>(10)? {
            None => Recorded::Released,
            Some(due_at) => Recorded::Slept { due_at: due_at.0 },
        },
        "step_began" => Recorded::StepBegan {
            position: r.get(9)?,
            deadline: r.get::<_, Option<Millis>>(10)?.map(|m| m.0),
        },
        "step_completed" => Recorded::StepCompleted {
            position: r.get(9)?,
        },
        "step_failed" => Recorded::StepFailed {
            position: r.get(9)?,
            error: error()?,
            due_at: r.get::<_, Option<Millis>>(10)?.map(|m| m.0),
        },
        "body_failed" => Recorded::BodyFailed {
            error: error()?,
            due_at: time(10)?,
        },
        "relabelled" => Recorded::Relabelled {
            from: r.get(16)?,
            to: r.get(5)?,
            ended: flag(r, 17)?,
        },
        "completed" => Recorded::Completed,
        "failed" => Recorded::Failed {
            error: error()?,
            lost_leases: r.get(8)?,
        },
        _ => {
            return Err(FromSqlError::InvalidType).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(e))
            });
        }
    };
    Ok(JournalRow {
        number: r.get(0)?,
        at: time(1)?,
        by: r.get::<_, Text<Emitter>>(2)?.0,
        recorded,
    })
}

const STEP_COLUMNS: &str = "position, name, once, input, execution, output, error_code, error_message, failures, error_step_position, error_step_name, sleep_until, deadline FROM steps";

// A local step may still be open. A carried step needs one outcome and matching origins
// before either BeginStep or ForkRun may use it.
const STEP_AT: &str = "WHERE run_id = COALESCE(
    (SELECT origin FROM carried_step_origins WHERE run_id=?1 AND position=?2), ?1) AND position = ?2
    AND (output IS NULL OR error_message IS NULL)
    AND (run_id=?1 OR output IS NOT NULL OR error_message IS NOT NULL)
    AND (error_step_position IS NULL) = (error_step_name IS NULL)
    AND (error_step_position IS NULL OR error_message IS NOT NULL)
    AND run_id = COALESCE((
        SELECT l.related_run FROM journal_related l JOIN journal j USING (run_id, number)
        WHERE (l.run_id, l.number, j.kind, j.position) = (?1, ?2+1, 'carried', ?2)), ?1)";

/// A status as stored, which only `Status::as_str` writes.
struct StoredStatus(Status);

impl FromSql for StoredStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Status::from_name(value.as_str()?)
            .map(Self)
            .ok_or(FromSqlError::InvalidType)
    }
}

fn row_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        forked_from: match r.get::<_, Option<Text<RunId>>>(25)? {
            Some(id) => Some(ironflowx_execution::ForkSource {
                run_id: id.0,
                step: r.get(26)?,
            }),
            None => None,
        },
        id: r.get::<_, Text<RunId>>(0)?.0,
        sequence: r.get(1)?,
        function: r.get(2)?,
        code: r.get(3)?,
        status: r.get::<_, StoredStatus>(4)?.0,
        // Exactly one of the two: a row with both, or neither, does not read.
        origin: match (r.get::<_, Option<Text<EventId>>>(6)?, r.get(5)?) {
            (Some(id), None) => Origin::Event(id.0),
            (None, Some(input)) => Origin::Input(input),
            (Some(_), Some(_)) => {
                let both = "a run holds its input or its event's ID, not both";
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    6,
                    Type::Text,
                    both.into(),
                ));
            }
            (None, None) => {
                return Err(rusqlite::Error::InvalidColumnType(
                    5,
                    "input".into(),
                    Type::Null,
                ));
            }
        },
        created_at: r.get::<_, Millis>(7)?.0,
        created_by: r.get::<_, Text<Emitter>>(8)?.0,
        due_at: r.get::<_, Option<Millis>>(9)?.map(|m| m.0),
        execution: r.get(10)?,
        lease_until: r.get::<_, Option<Millis>>(11)?.map(|m| m.0),
        lease_seconds: r.get(12)?,
        claimed_by: r.get::<_, Option<Text<Emitter>>>(13)?.map(|e| e.0),
        lost_leases: r.get(14)?,
        steps: r.get(15)?,
        step: r.get(16)?,
        output: r.get(17)?,
        // A code without its message, or a position without its name, is a store that has failed.
        error: match error_text(r, 18, 19)? {
            Some((code, message)) => Some(RunError {
                code,
                message,
                step: step_ref(r, 21)?,
            }),
            None => None,
        },
        ended_at: r.get::<_, Option<Millis>>(20)?.map(|m| m.0),
        body_failures: r.get(23)?,
        retry: r.get::<_, Option<u32>>(24)?.map(|target| match target {
            0 => RetryTarget::Body,
            position => RetryTarget::Step(position),
        }),
        relabelled: flag(r, 27)?,
        deadline: r.get::<_, Option<Millis>>(28)?.map(|m| m.0),
        timed_out: flag(r, 29)?,
        step_deadline: None,
        journal_length: 0,
    })
}

/// A relabel's or a step timeout's flag: exactly 0 or 1, where rusqlite would read any other
/// integer as `true`.
fn flag(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<bool> {
    match r.get::<_, i64>(i)? {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(rusqlite::Error::IntegralValueOutOfRange(i, other)),
    }
}

fn row_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<RunSummary> {
    Ok(RunSummary {
        id: r.get::<_, Text<RunId>>(0)?.0,
        sequence: r.get(1)?,
        function: r.get(2)?,
        code: r.get(3)?,
        status: r.get::<_, StoredStatus>(4)?.0,
        // Exactly one of the two, as `row_run` reads them.
        event: match (r.get::<_, Option<Text<EventId>>>(6)?, r.get::<_, bool>(5)?) {
            (Some(id), false) => Some(id.0),
            (None, true) => None,
            (Some(_), true) => {
                let both = "a run holds its input or its event's ID, not both";
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    6,
                    Type::Text,
                    both.into(),
                ));
            }
            (None, false) => {
                return Err(rusqlite::Error::InvalidColumnType(
                    5,
                    "input".into(),
                    Type::Null,
                ));
            }
        },
        created_at: r.get::<_, Millis>(7)?.0,
        created_by: r.get::<_, Text<Emitter>>(8)?.0,
        due_at: r.get::<_, Option<Millis>>(9)?.map(|m| m.0),
        execution: r.get(10)?,
        lease_until: r.get::<_, Option<Millis>>(11)?.map(|m| m.0),
        lost_leases: r.get(12)?,
        steps: r.get(13)?,
        step: r.get(14)?,
        // A run has an error when it has a message, which a list does not read; its code may be
        // absent (an executor may omit it). A code without a message, or a position without its
        // name, is a store that has failed, as `row_run` reads them.
        error: match (r.get::<_, Option<String>>(15)?, r.get::<_, bool>(19)?) {
            (code, true) => Some(ListedError {
                code,
                step: step_ref(r, 17)?,
            }),
            (None, false) => None,
            (Some(_), false) => {
                return Err(rusqlite::Error::InvalidColumnType(
                    19,
                    "error_message".into(),
                    Type::Null,
                ));
            }
        },
        ended_at: r.get::<_, Option<Millis>>(16)?.map(|m| m.0),
        body_failures: r.get(20)?,
    })
}

/// The step an error names: a position at `position_column`, its name in the next column.
fn step_ref(row: &rusqlite::Row<'_>, position_column: usize) -> rusqlite::Result<Option<StepRef>> {
    match row.get(position_column)? {
        Some(position) => Ok(Some(StepRef {
            position,
            name: row.get(position_column + 1)?,
        })),
        None => Ok(None),
    }
}

fn error_text(
    row: &rusqlite::Row<'_>,
    code_column: usize,
    message_column: usize,
) -> rusqlite::Result<Option<(Option<String>, String)>> {
    let code = row.get::<_, Option<String>>(code_column)?;
    match row.get(message_column)? {
        Some(message) => Ok(Some((code, message))),
        None if code.is_none() => Ok(None),
        None => Err(rusqlite::Error::InvalidColumnType(
            message_column,
            "error_message".into(),
            Type::Null,
        )),
    }
}

impl ReadStore<'_> {
    /// The functions `tail` selects, in its order, each with its triggers in name order.
    fn functions(
        &self,
        tail: &str,
        values: impl rusqlite::Params,
    ) -> rusqlite::Result<Vec<Function>> {
        let sql = format!("SELECT {FUNCTION_COLUMNS} {tail}");
        let mut rows = self.0.prepare(&sql)?;
        let rows = rows
            .query_map(values, |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, Millis>(5)?.0,
                    r.get::<_, Text<Emitter>>(6)?.0,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut triggers = self.0.prepare(
            "SELECT event_name FROM function_triggers WHERE function = ?1 ORDER BY event_name",
        )?;
        rows.into_iter()
            .map(
                |(name, code, attempts, first, max, put_at, put_by, run_timeout, step_timeout)| {
                    let triggers = triggers
                        .query_map([&name], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    Ok(Function {
                        definition: Definition {
                            name,
                            code,
                            triggers,
                            max_attempts: attempts,
                            first_delay_seconds: first,
                            max_delay_seconds: max,
                            run_timeout_seconds: run_timeout,
                            step_timeout_seconds: step_timeout,
                        },
                        put_at,
                        put_by,
                    })
                },
            )
            .collect()
    }
}

impl ExecutionView for ReadStore<'_> {
    type Error = StoreError;

    fn function(&self, name: &str) -> Result<Option<Function>, StoreError> {
        let functions = self.functions("WHERE name = ?1", params![name]);
        store_err(functions.map(|f| f.into_iter().next()))
    }

    fn triggered_by(&self, event: &str, other_than: &str) -> Result<u64, StoreError> {
        let sql = "SELECT COUNT(*) FROM function_triggers WHERE event_name = ?1 AND function <> ?2";
        store_err(self.0.query_row(sql, [event, other_than], |r| r.get(0)))
    }

    fn function_count(&self) -> Result<u64, StoreError> {
        store_err(
            self.0
                .query_row("SELECT COUNT(*) FROM functions", [], |r| r.get(0)),
        )
    }

    fn functions_after(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Function>, StoreError> {
        // No name is empty, so "" stands for "from the first".
        let after = after.unwrap_or_default();
        let tail = "WHERE name > ?1 ORDER BY name LIMIT ?2";
        store_err(self.functions(tail, params![after, limit]))
    }

    fn run(&self, id: RunId) -> Result<Option<Run>, StoreError> {
        let sql = format!("SELECT {RUN_COLUMNS} WHERE id = ?1");
        store_err(self.0.query_row(&sql, [id.to_string()], row_run).optional())
    }

    fn started(&self, key: &str) -> Result<Option<(RunId, String)>, StoreError> {
        // A key whose run is missing reads a NULL ID, which does not read as a run's.
        let sql = "SELECT r.id, r.function FROM run_start_keys k LEFT JOIN runs r ON r.id = k.run_id \
                   WHERE k.key = ?1";
        let started = self.0.query_row(sql, [key], |r| {
            Ok((r.get::<_, Text<RunId>>(0)?.0, r.get(1)?))
        });
        store_err(started.optional())
    }

    fn runs_before(
        &self,
        function: Option<&str>,
        code: Option<&str>,
        status: Option<Status>,
        event: Option<EventId>,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, StoreError> {
        // A cursor past every sequence SQLite stores lists from the newest, as none does.
        let before = before.and_then(|b| i64::try_from(b).ok());
        let event = event.map(|id| id.to_string());
        let status = status.map(Status::as_str);
        let sql = runs_sql(
            function.is_some(),
            code.is_some(),
            status.is_some(),
            event.is_some(),
            before.is_some(),
        );
        let mut values: Vec<(&str, &dyn ToSql)> = vec![(":limit", &limit)];
        let set = [
            (":before", before.as_ref().map(|b| b as &dyn ToSql)),
            (":function", function.as_ref().map(|f| f as &dyn ToSql)),
            (":code", code.as_ref().map(|c| c as &dyn ToSql)),
            (":status", status.as_ref().map(|s| s as &dyn ToSql)),
            (":event_id", event.as_ref().map(|e| e as &dyn ToSql)),
        ];
        values.extend(set.into_iter().filter_map(|(name, v)| v.map(|v| (name, v))));
        store_err((|| {
            let mut rows = self.0.prepare(&sql)?;
            rows.query_map(values.as_slice(), row_summary)?.collect()
        })())
    }

    fn recorded_origin(&self, run: RunId, position: u32) -> Result<Option<RunId>, StoreError> {
        // Check the metadata BeginStep and the carried journal entry decode. Check blob types so
        // even a large input or output stays in its row.
        let sql = format!(
            "SELECT run_id, name, once, typeof(input), typeof(output), error_code, error_message,
                    error_step_position, error_step_name, execution, failures FROM steps {STEP_AT}"
        );
        store_err(
            self.0
                .query_row(&sql, params![run.to_string(), position], |row| {
                    let origin = row.get::<_, Text<RunId>>(0)?.0;
                    row.get::<_, String>(1)?;
                    row.get::<_, bool>(2)?;
                    let input_type: String = row.get(3)?;
                    let output_type: String = row.get(4)?;
                    let error = error_text(row, 5, 6)?;
                    row.get::<_, Option<u32>>(7)?;
                    row.get::<_, Option<String>>(8)?;
                    row.get::<_, u32>(9)?;
                    row.get::<_, u32>(10)?;
                    if matches!(input_type.as_str(), "null" | "blob")
                        && matches!(output_type.as_str(), "null" | "blob")
                    {
                        return Ok((output_type == "blob" || error.is_some()).then_some(origin));
                    }
                    Err(rusqlite::Error::FromSqlConversionFailure(
                        4,
                        Type::Text,
                        "invalid recorded step outcome".into(),
                    ))
                }),
        )
    }

    fn step(&self, run: RunId, position: u32) -> Result<Step, StoreError> {
        let sql = format!("SELECT {STEP_COLUMNS} {STEP_AT}");
        let step = self
            .0
            .query_row(&sql, params![run.to_string(), position], |r| {
                let (position, name): (u32, String) = (r.get(0)?, r.get(1)?);
                let error = match error_text(r, 6, 7)? {
                    Some((code, message)) => Some(RunError {
                        code,
                        message,
                        step: step_ref(r, 9)?,
                    }),
                    None => None,
                };
                Ok(Step {
                    position,
                    name,
                    once: r.get(2)?,
                    input: r.get(3)?,
                    execution: r.get(4)?,
                    failures: r.get(8)?,
                    output: r.get(5)?,
                    error,
                    sleep_until: r.get::<_, Option<Millis>>(11)?.map(|m| m.0),
                    deadline: r.get::<_, Option<Millis>>(12)?.map(|m| m.0),
                })
            });
        // No row: a step the run counts is lost, so the read store has failed.
        store_err(step)
    }

    fn journal_rows(
        &self,
        run: RunId,
        position: Option<u32>,
        after: u32,
        budget: &mut PageBudget,
    ) -> Result<Vec<JournalRow>, StoreError> {
        store_err((|| {
            // The row's payload first, from lengths alone: SQLite takes a blob's length from its
            // row's header, so the row that ends the page is never read.
            let mut sizes = self.0.prepare(JOURNAL_SIZES)?;
            let sql = format!("SELECT {JOURNAL_COLUMNS} WHERE run_id = ?1 AND number = ?2");
            let mut row = self.0.prepare(&sql)?;
            let id = run.to_string();
            let mut rows = Vec::new();
            // Both statements read one snapshot, the open query's.
            let mut sized = sizes.query(params![id, after, position])?;
            // By position, the latest claim not yet read: read before the step's next row, for
            // its execution, and asking nothing of the budget.
            let mut claim = None;
            while let Some(size) = sized.next()? {
                let number: u32 = size.get(0)?;
                if position.is_some() && size.get::<_, bool>(1)? {
                    claim = Some(number);
                    continue;
                }
                if !budget.take(size.get(2)?) {
                    break;
                }
                if let Some(claim) = claim.take() {
                    rows.push(row.query_row(params![id, claim], row_journal)?);
                }
                rows.push(row.query_row(params![id, number], row_journal)?);
            }
            // Entries without their run are a store that lost its row.
            if !rows.is_empty() {
                let sql = "SELECT 1 FROM runs WHERE id = ?1";
                self.0.query_row(sql, [&id], |_| Ok(()))?;
            }
            Ok(rows)
        })())
        .and_then(|rows| {
            for row in &rows {
                if let Recorded::Carried { position, origin } = row.recorded
                    && self.recorded_origin(run, position)? != Some(origin)
                {
                    return Err(StoreError(rusqlite::Error::FromSqlConversionFailure(
                        15,
                        Type::Text,
                        "carried entry and recorded origin disagree".into(),
                    )));
                }
            }
            Ok(rows)
        })
    }

    fn deadlines(&self, limit: u32) -> Result<Vec<(RunId, Timestamp)>, StoreError> {
        let mut stmt = store_err(self.0.prepare(
            "SELECT id, deadline FROM runs
             WHERE deadline IS NOT NULL AND status IN ('queued', 'running')
             ORDER BY deadline, id LIMIT ?1",
        ))?;
        let rows = stmt.query_map([limit], |r| {
            Ok((r.get::<_, Text<RunId>>(0)?.0, r.get::<_, Millis>(1)?.0))
        });
        store_err(rows.and_then(|rows| rows.collect()))
    }

    /// Reads the steps in stored order, keeping the `limit` earliest by effective deadline, then
    /// run ID as text, and stops at the first row whose stored deadline and ID sort after the last
    /// one kept: an effective deadline is never before its stored one ([`step_due_at`]), so no
    /// later row can be kept. So it reads one row past the limit when the open protects none of
    /// them, and past that only the rows the open's protection could reorder.
    ///
    /// [`step_due_at`]: ironflowx_execution::step_due_at
    fn step_deadlines(
        &self,
        now: Timestamp,
        opened: Timestamp,
        limit: u32,
    ) -> Result<Vec<(RunId, u32, Timestamp)>, StoreError> {
        let limit = limit as usize;
        let mut stmt = store_err(self.0.prepare(STEP_DEADLINES_SQL))?;
        let mut rows = store_err(stmt.query([now.as_millis()]))?;
        // Kept in order: effective deadline, run ID as text, the ID, the position.
        let mut kept: Vec<(Timestamp, String, RunId, u32)> = Vec::new();
        while let Some(r) = store_err(rows.next())? {
            let text: String = store_err(r.get(0))?;
            let deadline = store_err(r.get::<_, Millis>(2))?.0;
            if kept.len() == limit
                && kept
                    .last()
                    .is_none_or(|last| (deadline, &text) > (last.0, &last.1))
            {
                break;
            }
            let id = store_err(text.parse().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e))
            }))?;
            let effective =
                ironflowx_execution::step_due_at(deadline, store_err(r.get(3))?, opened);
            let key = (effective, text);
            let at = kept.partition_point(|k| (k.0, &k.1) <= (key.0, &key.1));
            kept.insert(at, (key.0, key.1, id, store_err(r.get(1))?));
            kept.truncate(limit);
        }
        Ok(kept
            .into_iter()
            .map(|(effective, _, id, position)| (id, position, effective))
            .collect())
    }

    fn journal_before(
        &self,
        run: RunId,
        through: u32,
        positions: &[u32],
    ) -> Result<JournalBefore, StoreError> {
        store_err((|| {
            let id = run.to_string();
            // The latest claim by number, whose execution must read: none before is execution 0.
            let execution = self
                .0
                .query_row(
                    "SELECT execution FROM journal
                     WHERE run_id = ?1 AND number <= ?2 AND kind = 'claimed'
                     ORDER BY number DESC LIMIT 1",
                    params![id, through],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let body_failures = self.0.query_row(
                "SELECT COUNT(*) FROM journal
                 WHERE run_id = ?1 AND number <= ?2 AND kind = 'body_failed'",
                params![id, through],
                |r| r.get(0),
            )?;
            let mut failures = self.0.prepare(
                "SELECT position, error_code, COUNT(*) FROM journal
                 WHERE run_id = ?1 AND number <= ?2 AND kind = 'step_failed' AND position = ?3
                 GROUP BY error_code",
            )?;
            let mut step_failures = Vec::new();
            // Each position once, as the memory store counts it.
            for position in positions.iter().collect::<std::collections::BTreeSet<_>>() {
                let rows = failures.query_map(params![id, through, position], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
                for row in rows {
                    step_failures.push(row?);
                }
            }
            Ok(JournalBefore {
                execution,
                body_failures,
                step_failures,
            })
        })())
    }

    fn triggered(&self, event: &str) -> Result<Vec<ironflowx_execution::Triggered>, StoreError> {
        store_err((|| {
            let mut rows = self.0.prepare(
                "SELECT f.name, f.code, f.run_timeout_seconds FROM function_triggers t
                 JOIN functions f ON f.name = t.function WHERE t.event_name = ?1 ORDER BY f.name",
            )?;
            rows.query_map([event], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect()
        })())
    }

    fn run_event(&self, id: EventId) -> Result<Event, StoreError> {
        // No row: an event a run names is lost, so the read store has failed.
        let sql = format!("SELECT {EVENT_COLUMNS} WHERE id = ?1");
        store_err(self.0.query_row(&sql, [id.to_string()], row_event))
    }

    fn last_run_sequence(&self) -> Result<u64, StoreError> {
        let sql = "SELECT COALESCE(MAX(sequence), 0) FROM runs";
        store_err(self.0.query_row(sql, [], |r| r.get(0)))
    }

    fn claimable(
        &self,
        pairs: &[(String, String)],
        now: Timestamp,
        opened: Timestamp,
        skip: u32,
    ) -> Result<Option<Run>, StoreError> {
        if pairs.is_empty() {
            return Ok(None);
        }
        let sql = claim_sql(pairs.len());
        let (millis, opened) = (now.as_millis(), opened.as_millis());
        let near = opened.saturating_add(longest_lease());
        let more = skip.saturating_add(1);
        let mut values: Vec<&dyn ToSql> = vec![&millis, &skip, &more, &opened, &near];
        for (name, code) in pairs {
            values.push(name);
            values.push(code);
        }
        store_err(
            self.0
                .query_row(&sql, params_from_iter(values), row_run)
                .optional(),
        )
    }

    fn held(
        &self,
        function: &str,
        code: &str,
        now: Timestamp,
        opened: Timestamp,
    ) -> Result<u64, StoreError> {
        let sql = format!(
            "SELECT COUNT(*) FROM runs WHERE function = ?1 AND code = ?2 AND status = 'running' \
             AND {} > ?3",
            may_take("?4")
        );
        let values = params![function, code, now.as_millis(), opened.as_millis()];
        store_err(self.0.query_row(&sql, values, |r| r.get(0)))
    }

    fn queued_because(&self, run: RunId) -> Result<QueuedBecause, StoreError> {
        let kind = self
            .0
            .query_row(QUEUED_BECAUSE_SQL, [run.to_string()], |r| {
                let kind: String = r.get(0)?;
                let slept = r.get::<_, Option<Millis>>(1)?.is_some();
                Ok(match kind.as_str() {
                    "created" => QueuedBecause::Created,
                    "released" if slept => QueuedBecause::Slept,
                    "released" => QueuedBecause::Released,
                    "relabelled" => QueuedBecause::Relabelled,
                    "fork_from" => QueuedBecause::Forked,
                    "step_failed" | "body_failed" => QueuedBecause::Retried,
                    _ => return Err(rusqlite::Error::InvalidColumnType(0, kind, Type::Text)),
                })
            });
        // No row: a run's journal is lost, so the read store has failed.
        store_err(kind)
    }

    fn journal_length(&self, run: RunId) -> Result<u32, StoreError> {
        let sql = "SELECT number FROM journal WHERE run_id = ?1 ORDER BY number DESC LIMIT 1";
        // No row: a run's journal is lost, so the read store has failed.
        store_err(self.0.query_row(sql, [run.to_string()], |r| r.get(0)))
    }
}

/// `ExecutionView::step_deadlines`: ?1 is the time. The open steps with a deadline that count, in
/// `steps_by_deadline`'s order, with each run's lease length, for [`ExecutionView::step_deadlines`]
/// to read only as far as it must.
const STEP_DEADLINES_SQL: &str = "SELECT r.id, s.position, s.deadline, r.lease_seconds
    FROM steps s CROSS JOIN runs r ON r.id = s.run_id AND r.steps = s.position
    WHERE s.deadline IS NOT NULL AND s.output IS NULL AND s.error_message IS NULL
    AND r.status = 'running' AND (r.deadline IS NULL OR r.deadline > ?1)
    AND s.execution = r.execution
    ORDER BY s.deadline, s.run_id";

/// The kind and due time of the latest journal entry that left the run ?1 queued.
const QUEUED_BECAUSE_SQL: &str = "SELECT kind, due_at FROM journal WHERE run_id = ?1
    AND (kind IN ('created', 'fork_from', 'released', 'relabelled', 'body_failed')
    OR (kind = 'step_failed' AND due_at IS NOT NULL))
    ORDER BY number DESC LIMIT 1";

impl ReadStore<'_> {
    /// The earliest time a claim of one of `pairs` may take a run, due or not: a queued run's due
    /// time, or, for a running run, the later of its lease's deadline and `opened` plus its
    /// length (a lapsed lease is due when it may be taken); `None` when there is neither. What a
    /// waiting claim reads (D113).
    pub(crate) fn earliest_due(
        &self,
        pairs: &[(String, String)],
        opened: Timestamp,
    ) -> Result<Option<Timestamp>, StoreError> {
        if pairs.is_empty() {
            return Ok(None);
        }
        let sql = earliest_due_sql(pairs.len());
        let opened = opened.as_millis();
        let near = opened.saturating_add(longest_lease());
        let mut values: Vec<&dyn ToSql> = vec![&opened, &near];
        for (name, code) in pairs {
            values.push(name);
            values.push(code);
        }
        let due = self.0.query_row(&sql, params_from_iter(values), |r| {
            r.get::<_, Option<Millis>>(0)
        });
        store_err(due).map(|due| due.map(|m| m.0))
    }
}

#[cfg(test)]
mod event_index {
    use super::*;

    #[test]
    fn creating_the_index_reports_a_write_refusal() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.pragma_update(None, "query_only", true).unwrap();

        let Err(err) = with_later_indexes(conn) else {
            panic!("index creation reported success on a query-only connection");
        };
        assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::ReadOnly));
    }
}

#[cfg(test)]
mod retry_plan {
    use super::*;

    /// A store #361 wrote holds `steps_by_deadline` without `once` steps: its open replaces the
    /// index with this version's, so a final timeout's query reads it rather than scan the steps
    /// (review round 1 of #362), and a store that has it keeps it. That build also kept an open
    /// step's deadline after its execution ended, short of the run's failure: the replacement
    /// clears those, a queued run's, one an earlier execution began and a `once` step's whose
    /// later begin recorded an unknown outcome, and keeps a running execution's own and a step's
    /// its own execution resolved, as a rebuild does (review rounds 3 and 4).
    #[test]
    fn an_open_replaces_a_step_deadline_index_that_leaves_out_once_steps() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(
            "DROP INDEX steps_by_deadline;
             CREATE INDEX steps_by_deadline ON steps (deadline, run_id)
                 WHERE deadline IS NOT NULL AND output IS NULL AND error_message IS NULL
                 AND once = 0;",
        )
        .unwrap();
        let ids = [1, 2, 3, 4].map(|n| format!("0190b5f0-0000-7000-8000-00000000000{n}"));
        for (sequence, (id, status, execution, steps)) in [
            (&ids[0], "queued", 1, 3),
            (&ids[1], "running", 2, 1),
            (&ids[2], "running", 1, 1),
            (&ids[3], "running", 2, 1),
        ]
        .into_iter()
        .enumerate()
        {
            conn.execute(
                "INSERT INTO runs (id, sequence, function, code, status, created_at, created_by,
                 execution, lease_seconds, lost_leases, steps)
                 VALUES (?1, ?2, 'charge', 'v1', ?3, 0, 'embedder:worker', ?4, 30, 0, ?5)",
                params![id, sequence, status, execution, steps],
            )
            .unwrap();
        }
        for (id, position, output, error, code) in [
            (&ids[0], 1, Some(b"1".as_slice()), None, None),
            (&ids[0], 2, None, Some("declined"), Some("card")),
            (&ids[0], 3, None, None, None),
            (&ids[1], 1, None, None, None),
            (&ids[2], 1, None, None, None),
            // Execution 2's begin of execution 1's open `once` step (RUN-5).
            (
                &ids[3],
                1,
                None,
                Some("unknown"),
                Some("ironflowx.unknown_outcome"),
            ),
        ] {
            conn.execute(
                "INSERT INTO steps (run_id, position, name, once, execution, output,
                 error_message, error_code, deadline)
                 VALUES (?1, ?2, 'pay', 0, 1, ?3, ?4, ?5, ?2 * 10000)",
                params![id, position, output, error, code],
            )
            .unwrap();
        }
        // Only a `once` step records an unknown outcome (step 5 check 1).
        conn.execute("UPDATE steps SET once = 1 WHERE run_id = ?1", [&ids[3]])
            .unwrap();
        let deadlines = |conn: &Connection| -> Vec<Option<i64>> {
            let mut read = conn
                .prepare("SELECT deadline FROM steps ORDER BY run_id, position")
                .unwrap();
            read.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(
            deadlines(&conn),
            [
                Some(10_000),
                Some(20_000),
                Some(30_000),
                Some(10_000),
                Some(10_000),
                Some(10_000)
            ]
        );
        let index = |conn: &Connection| -> String {
            conn.query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'steps_by_deadline'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let want = steps_by_deadline!().trim_end_matches(';');
        assert_ne!(index(&conn), want);
        let conn = with_later_indexes(conn).unwrap();
        assert_eq!(index(&conn), want);
        assert_eq!(
            deadlines(&conn),
            [Some(10_000), Some(20_000), None, None, Some(10_000), None]
        );
        let entries: u32 = conn
            .query_row(
                "SELECT count(*) FROM steps INDEXED BY steps_by_deadline
                 WHERE deadline IS NOT NULL AND output IS NULL AND error_message IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(entries, 1, "only the running execution's own step");
        // Kept: a second open changes no schema.
        let version = |conn: &Connection| -> i64 {
            conn.query_row("PRAGMA schema_version", [], |r| r.get(0))
                .unwrap()
        };
        let before = version(&conn);
        let conn = with_later_indexes(conn).unwrap();
        assert_eq!((version(&conn), index(&conn)), (before, want.to_owned()));
    }

    #[test]
    fn retry_updates_find_only_the_run_and_its_step_by_primary_key() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        const STEP_BY_KEY: &str =
            "SEARCH steps USING INDEX sqlite_autoindex_steps_1 (run_id=? AND position=?)";
        const RUN_BY_KEY: &str = "SEARCH runs USING INDEX sqlite_autoindex_runs_1 (id=?)";
        for (sql, expected) in [
            (RETRY_STEP, &[STEP_BY_KEY][..]),
            (RETRY_RUN, &[RUN_BY_KEY]),
            (RECORD_TERMINAL_REPORT, &[RUN_BY_KEY]),
            // The clear finds the open step by key, the run's last position (review round 3).
            (
                END_EXECUTION,
                &[STEP_BY_KEY, "SCALAR SUBQUERY 1", RUN_BY_KEY],
            ),
        ] {
            let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let values = std::iter::repeat_n(rusqlite::types::Null, plan.parameter_count());
            let steps = plan
                .query_map(params_from_iter(values), |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(steps, expected, "{sql}");
        }
    }

    /// A step row whose run ID, position or lease length does not read as one is the store's
    /// error, naming the column, not a default that would list it. A blob, since a text column
    /// stores a number as text.
    #[test]
    fn an_unreadable_step_deadline_row_is_the_stores_error() {
        use rusqlite::types::Value;
        let id = "0190b5f0-0000-7000-8000-000000000001";
        for (column, run, position, lease) in [
            (
                "id",
                Value::Blob(vec![7]),
                Value::Integer(1),
                Value::Integer(30),
            ),
            (
                "position",
                Value::Text(id.into()),
                Value::Text("one".into()),
                Value::Integer(30),
            ),
            (
                "lease_seconds",
                Value::Text(id.into()),
                Value::Integer(1),
                Value::Text("long".into()),
            ),
        ] {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute(
                "INSERT INTO runs (id, sequence, function, code, status, created_at, created_by,
                 execution, lease_seconds, lost_leases, steps)
                 VALUES (?1, 1, 'charge', 'v1', 'running', 0, 'embedder:worker', 1, ?3, 0, ?2)",
                params![run, position, lease],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (run_id, position, name, once, execution, deadline)
                 VALUES (?1, ?2, 'pay', 0, 1, 40000)",
                params![run, position],
            )
            .unwrap();
            let read = ReadStore(&conn).step_deadlines(
                Timestamp::from_millis(0),
                Timestamp::from_millis(0),
                1,
            );
            let err = format!("{read:?}");
            assert!(
                err.contains("InvalidColumnType(") && err.contains(&format!("{column:?}")),
                "{column}: {err}"
            );
        }
    }

    /// An open's index work reports SQLite's error, never a store opened without it: replacing
    /// a #361 index on a connection that may not write, once the indexes created before are
    /// there; and an index whose recorded SQL does not read as text (review round 2 of #362).
    #[test]
    fn the_step_deadline_index_repair_reports_its_errors() {
        let later = "CREATE INDEX events_by_name ON events (name, sequence);
             CREATE INDEX runs_by_code ON runs (code, sequence);
             CREATE INDEX runs_by_code_status ON runs (code, status, sequence);";
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(later).unwrap();
        conn.execute_batch(
            "DROP INDEX steps_by_deadline;
             CREATE INDEX steps_by_deadline ON steps (deadline, run_id) WHERE once = 0;",
        )
        .unwrap();
        conn.pragma_update(None, "query_only", true).unwrap();
        let Err(err) = with_later_indexes(conn) else {
            panic!("the index's replacement reported success on a query-only connection");
        };
        assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::ReadOnly));

        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(
            "PRAGMA writable_schema = ON;
             UPDATE sqlite_master SET sql = CAST(sql AS BLOB) WHERE name = 'steps_by_deadline';
             PRAGMA writable_schema = OFF;",
        )
        .unwrap();
        let Err(err) = with_later_indexes(conn) else {
            panic!("an unreadable index definition reported success");
        };
        assert!(
            matches!(err, rusqlite::Error::InvalidColumnType(0, ref name, Type::Blob) if name == "sql"),
            "{err:?}"
        );
    }

    /// A row that fails while SQLite steps the query, here the second run's lease, whose
    /// computation overflows through a view over `runs`, is the store's error, not the list read
    /// so far, nor an empty one (review rounds 2 and 3).
    #[test]
    fn a_step_deadline_read_that_fails_midway_is_the_stores_error() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let ids = [1, 2].map(|n| format!("0190b5f0-0000-7000-8000-00000000000{n}"));
        for (n, (id, deadline)) in ids.iter().zip([40_000, 40_001]).enumerate() {
            conn.execute(
                "INSERT INTO runs (id, sequence, function, code, status, created_at, created_by,
                 execution, lease_seconds, lost_leases, steps)
                 VALUES (?1, ?2, 'charge', 'v1', 'running', 0, 'embedder:worker', 1, 30, 0, 1)",
                params![id, n],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (run_id, position, name, once, execution, deadline)
                 VALUES (?1, 1, 'pay', 0, 1, ?2)",
                params![id, deadline],
            )
            .unwrap();
        }
        conn.execute_batch(&format!(
            "CREATE TEMP VIEW runs AS SELECT id, steps, status, deadline, execution,
             CASE id WHEN '{}' THEN abs(-9223372036854775808) ELSE lease_seconds END
             AS lease_seconds FROM main.runs",
            ids[1]
        ))
        .unwrap();
        let read = ReadStore(&conn).step_deadlines(
            Timestamp::from_millis(0),
            Timestamp::from_millis(0),
            2,
        );
        assert!(format!("{read:?}").contains("integer overflow"), "{read:?}");
    }

    /// A store a #361 build wrote can hold an open step's deadline after its execution ended,
    /// which a fold now clears: the query lists neither a queued run's step nor one an earlier
    /// execution began, only the running run's own (D178).
    #[test]
    fn a_step_deadline_left_by_an_earlier_build_is_not_listed() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let ids = [1, 2, 3].map(|n| format!("0190b5f0-0000-7000-8000-00000000000{n}"));
        for (sequence, (id, status, execution)) in [
            (&ids[0], "queued", 1),
            (&ids[1], "running", 2),
            (&ids[2], "running", 1),
        ]
        .into_iter()
        .enumerate()
        {
            conn.execute(
                "INSERT INTO runs (id, sequence, function, code, status, created_at, created_by,
                 execution, lease_seconds, lost_leases, steps)
                 VALUES (?1, ?2, 'charge', 'v1', ?3, 0, 'embedder:worker', ?4, 30, 0, 1)",
                params![id, sequence, status, execution],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (run_id, position, name, once, execution, deadline)
                 VALUES (?1, 1, 'pay', 0, 1, 40000)",
                [id],
            )
            .unwrap();
        }
        let listed = ReadStore(&conn)
            .step_deadlines(Timestamp::from_millis(0), Timestamp::from_millis(0), 10)
            .unwrap();
        assert_eq!(
            listed,
            [(ids[2].parse().unwrap(), 1, Timestamp::from_millis(40_000))]
        );
    }

    /// `steps_by_deadline` holds an open step with a deadline, `once` or not, since a final
    /// timeout fires too (T5), and no step that lacks either: each step is inserted alone, and the
    /// index's rows, `ANALYZE`'s first figure, counted after each, so each one's membership reads.
    #[test]
    fn the_step_deadline_index_holds_only_open_timed_steps() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let rows = |conn: &Connection| -> u32 {
            conn.execute_batch("ANALYZE steps").unwrap();
            conn.query_row(
                "SELECT stat FROM sqlite_stat1 WHERE idx = 'steps_by_deadline'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .unwrap()
            .map_or(0, |stat| stat.split(' ').next().unwrap().parse().unwrap())
        };
        let mut held = Vec::new();
        for (position, deadline, output, error, once) in [
            (1, Some(5), None, None, 0),
            (2, None, None, None, 0),
            (3, Some(5), Some(b"1".as_slice()), None, 0),
            (4, Some(5), None, Some("declined"), 0),
            (5, Some(5), None, None, 1),
        ] {
            let before = rows(&conn);
            conn.execute(
                "INSERT INTO steps (run_id, position, name, once, execution, output,
                 error_message, deadline) VALUES ('r', ?1, 'pay', ?2, 1, ?3, ?4, ?5)",
                params![position, once, output, error, deadline],
            )
            .unwrap();
            held.push((position, rows(&conn) - before));
        }
        assert_eq!(held, [(1, 1), (2, 0), (3, 0), (4, 0), (5, 1)]);
    }

    /// `step_deadlines` stops at the first row no later row can beat, reading it and none past
    /// it: a row after it whose deadline is text, which sorts after every number and does not read
    /// as a time, is never read at the limit, and is read, failing, at one more (review round 1 of
    /// #362: the read was unbounded).
    #[test]
    fn the_step_deadline_read_stops_at_the_first_row_that_cannot_be_kept() {
        use rusqlite::types::Value;
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        // The order is the query's, not the index's by chance: an unordered read comes back
        // reversed.
        conn.pragma_update(None, "reverse_unordered_selects", true)
            .unwrap();
        let first: RunId = "0190b5f0-0000-7000-8000-000000000001".parse().unwrap();
        for (sequence, id, deadline) in [
            (1, first.to_string(), Value::Integer(40_000)),
            (
                2,
                "0190b5f0-0000-7000-8000-000000000002".into(),
                Value::Integer(50_000),
            ),
            (
                3,
                "0190b5f0-0000-7000-8000-000000000003".into(),
                Value::Text("later".into()),
            ),
        ] {
            conn.execute(
                "INSERT INTO runs (id, sequence, function, code, status, created_at, created_by,
                 execution, lease_seconds, lost_leases, steps)
                 VALUES (?1, ?2, 'charge', 'v1', 'running', 0, 'embedder:worker', 1, 30, 0, 1)",
                params![id, sequence],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (run_id, position, name, once, execution, deadline)
                 VALUES (?1, 1, 'pay', 0, 1, ?2)",
                params![id, deadline],
            )
            .unwrap();
        }
        let read = |limit| {
            ReadStore(&conn).step_deadlines(
                Timestamp::from_millis(0),
                Timestamp::from_millis(0),
                limit,
            )
        };
        assert_eq!(
            read(1).unwrap(),
            [(first, 1, Timestamp::from_millis(40_000))]
        );
        assert!(read(2).is_err());
    }

    /// Fire's and `next_deadline`'s step query reads the open steps with a deadline through their
    /// index, then each one's run by key: no running run without a timed step is read (SPEC-9,
    /// review round 4). It reads in the index's order and sorts nothing, so `step_deadlines` can
    /// stop reading once no later row can win (review round 1 of #362).
    #[test]
    fn the_step_deadline_query_reads_only_timed_steps() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let mut plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {STEP_DEADLINES_SQL}"))
            .unwrap();
        let values = std::iter::repeat_n(rusqlite::types::Null, plan.parameter_count());
        let steps = plan
            .query_map(params_from_iter(values), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            steps,
            [
                "SEARCH s USING INDEX steps_by_deadline (deadline>?)",
                "SEARCH r USING INDEX sqlite_autoindex_runs_1 (id=?)",
            ]
        );
    }
}

#[cfg(test)]
mod contract_tests;
