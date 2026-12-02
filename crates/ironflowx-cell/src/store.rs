//! The read store: `read.db`, derived from the log and never trusted over it (D14).

use std::fmt;
use std::path::Path;

use ironflowx_core::{ContentType, Emitter, EnvRef, EventId, RunId, Timestamp};
use ironflowx_events::{Event, EventTables, EventsView, PageBudget};
use ironflowx_execution::{
    Definition, ExecutionTables, ExecutionView, Function, JournalEntry, JournalKind, ListedError,
    Noted, Origin, RetryTarget, Run, RunError, RunSummary, Status, Step, StepRef,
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

const SCHEMA: &str = "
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
CREATE TABLE idempotency (key TEXT PRIMARY KEY, event_id TEXT NOT NULL);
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
    put_by TEXT NOT NULL
);
CREATE TABLE triggers (
    function TEXT NOT NULL,
    event_name TEXT NOT NULL,
    PRIMARY KEY (function, event_name)
);
-- What an emit reads: the functions an event name triggers.
CREATE INDEX triggers_by_event ON triggers (event_name, function);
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
    retry_target INTEGER
);
-- The claim's query: a pair queued by due time, and running by lease deadline, which its two
-- running branches, before and past the open's protection, share.
CREATE INDEX runs_due ON runs (function, code, status, due_at, sequence);
CREATE INDEX runs_lapse ON runs (function, code, status, lease_until, sequence);
-- A list's filters, each read newest first.
CREATE INDEX runs_by_event ON runs (event_id, sequence);
CREATE INDEX runs_by_function ON runs (function, sequence);
CREATE INDEX runs_by_function_status ON runs (function, status, sequence);
CREATE INDEX runs_by_status ON runs (status, sequence);
-- A start's idempotency key and the run it created, for as long as the run lasts.
CREATE TABLE start_keys (key TEXT PRIMARY KEY, run_id TEXT NOT NULL);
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
    PRIMARY KEY (run_id, position)
);
-- A run's journal (D140): an entry's kind and the fields the kind has, each failure's error among
-- them; a step's input and output stay in its row, and a run's input and output in its row.
CREATE TABLE journal (
    run_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    kind TEXT NOT NULL,
    at INTEGER NOT NULL,
    by TEXT NOT NULL,
    execution INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    lost_leases INTEGER,
    code TEXT,
    lease_until INTEGER,
    position INTEGER,
    final INTEGER,
    due_at INTEGER,
    error_code TEXT,
    error_message TEXT,
    error_step_position INTEGER,
    error_step_name TEXT,
    PRIMARY KEY (run_id, number)
);
";

/// Opens `read.db` if it exists, has `meta`, agrees with the genesis record and is not ahead of
/// the log. Otherwise, or with `rebuild`, deletes it and creates an empty one at applied
/// position 0.
pub(crate) fn open(
    dir: &Path,
    env: EnvRef,
    watermark: u64,
    rebuild: bool,
) -> std::io::Result<Connection> {
    let path = dir.join("read.db");
    if !rebuild && let Some(conn) = existing(&path, env, watermark) {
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

/// The indexes added after a store's tables were set: an existing store gains them at open, with
/// no rebuild. A list's filters by an event's name, and by a run's code label (D139).
fn with_later_indexes(conn: Connection) -> rusqlite::Result<Connection> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS events_by_name ON events (name, sequence);
         CREATE INDEX IF NOT EXISTS runs_by_code ON runs (code, sequence);
         CREATE INDEX IF NOT EXISTS runs_by_code_status ON runs (code, status, sequence);",
    )?;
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

fn existing(path: &Path, env: EnvRef, watermark: u64) -> Option<Connection> {
    if !path.exists() {
        return None;
    }
    let conn = Connection::open(path).ok()?;
    let agrees = ours(&conn, env).is_some_and(|applied| applied <= watermark);
    // `meta` can agree while the tables are damaged, and replay may touch none of them.
    let intact = || -> rusqlite::Result<bool> {
        conn.prepare(&format!("SELECT {EVENT_COLUMNS} LIMIT 0"))?;
        conn.prepare("SELECT key, event_id FROM idempotency LIMIT 0")?;
        conn.prepare(&format!("SELECT {FUNCTION_COLUMNS} LIMIT 0"))?;
        conn.prepare("SELECT function, event_name FROM triggers LIMIT 0")?;
        conn.prepare(&format!("SELECT {RUN_COLUMNS} LIMIT 0"))?;
        // `run_id` too, which the step lookup reads beside the columns it returns.
        conn.prepare(&format!("SELECT run_id, {STEP_COLUMNS} LIMIT 0"))?;
        conn.prepare("SELECT key, run_id FROM start_keys LIMIT 0")?;
        // A store made before the journal lacks it, and is rebuilt from the log (D143); so is one
        // a writer before the journal has since folded into.
        conn.prepare(JOURNAL_SQL)?;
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
        for entry in &entries.execution {
            ironflowx_execution::fold(&mut Tables(&tx), entry, entries.record.time, emitted_by)?;
        }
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
            self.0
                .execute("INSERT INTO idempotency VALUES (?1, ?2)", params![key, id])?;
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
        let sql = "SELECT event_id FROM idempotency WHERE key = ?1";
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
            "INSERT OR REPLACE INTO functions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                d.name,
                d.code,
                d.max_attempts,
                d.first_delay_seconds,
                d.max_delay_seconds,
                Millis(f.put_at),
                f.put_by.to_string()
            ],
        )?;
        self.0
            .execute("DELETE FROM triggers WHERE function = ?1", [&d.name])?;
        for trigger in &d.triggers {
            self.0.execute(
                "INSERT INTO triggers VALUES (?1, ?2)",
                params![d.name, trigger],
            )?;
        }
        Ok(())
    }

    fn create_run(&mut self, r: &Run) -> rusqlite::Result<()> {
        self.0.execute(
            &format!("INSERT INTO runs ({RUN_FIELDS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)"),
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
        one(self.0.execute(
            "UPDATE runs SET status = 'running', execution = ?2, lease_until = ?3,
             lease_seconds = ?4, claimed_by = ?5, due_at = NULL, retry_target = NULL WHERE id = ?1",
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
        one(self.0.execute(
            "UPDATE runs SET status = 'queued', due_at = ?2, lease_until = NULL
             WHERE id = ?1 AND status = 'running'",
            params![run.to_string(), Millis(at)],
        )?)
    }

    fn begin_step(&mut self, run: RunId, s: &Step) -> rusqlite::Result<()> {
        let id = run.to_string();
        // Begun again: only the execution changes, only while the step is open, and only under
        // its name, which the run's open step then keeps. A step the run counts is never
        // inserted, so a missing counted step stays the store's error (#309).
        one(self.0.execute(
            "INSERT INTO steps (run_id, position, name, once, input, execution)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6
             WHERE ?2 > (SELECT steps FROM runs WHERE id = ?1)
                OR EXISTS (SELECT 1 FROM steps WHERE run_id = ?1 AND position = ?2)
             ON CONFLICT (run_id, position) DO UPDATE SET execution = excluded.execution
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
        one(self.0.execute(
            "UPDATE runs SET status = 'failed', error_code = ?2, error_message = ?3, ended_at = ?4,
             lease_until = NULL, error_step_position = ?5, error_step_name = ?6
             WHERE id = ?1 AND status = 'running'",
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

    fn start_key(&mut self, key: &str, run: RunId) -> rusqlite::Result<()> {
        self.0.execute(
            "INSERT INTO start_keys VALUES (?1, ?2)",
            params![key, run.to_string()],
        )?;
        Ok(())
    }

    fn append_journal(
        &mut self,
        run: RunId,
        at: Timestamp,
        by: &Emitter,
        noted: &Noted,
    ) -> rusqlite::Result<()> {
        let mut execution = None;
        let mut code = None;
        let mut lease_until = None;
        let mut position = None;
        let mut final_failure = None;
        let mut due = None;
        let mut error = None;
        let mut lost = false;
        let kind = match noted {
            Noted::Created { code: c } => {
                code = Some(c);
                "created"
            }
            Noted::Claimed {
                execution: e,
                lease_until: l,
            } => {
                execution = Some(*e);
                lease_until = Some(Millis(*l));
                "claimed"
            }
            Noted::Released => "released",
            Noted::StepBegan {
                execution: e,
                position: p,
            } => {
                execution = Some(*e);
                position = Some(*p);
                "step_began"
            }
            Noted::StepCompleted { position: p } => {
                position = Some(*p);
                "step_completed"
            }
            Noted::StepFailed {
                position: p,
                error: e,
                final_failure: f,
                due_at,
            } => {
                position = Some(*p);
                final_failure = Some(*f);
                due = due_at.map(Millis);
                error = Some(e);
                "step_failed"
            }
            Noted::BodyFailed { error: e, due_at } => {
                due = Some(Millis(*due_at));
                error = Some(e);
                "body_failed"
            }
            Noted::Completed => "completed",
            Noted::Failed {
                error: e,
                lost_leases,
            } => {
                error = Some(e);
                lost = *lost_leases;
                "failed"
            }
        };
        let step = error.and_then(|e| e.step.as_ref());
        one(self.0.execute(
            APPEND_JOURNAL,
            params![
                run.to_string(),
                kind,
                Millis(at),
                by.to_string(),
                execution,
                lost,
                code,
                lease_until,
                position,
                final_failure,
                due,
                error.and_then(|e| e.code.as_ref()),
                error.map(|e| &e.message),
                step.map(|s| s.position),
                step.map(|s| &s.name),
            ],
        )?)
    }
}

/// An entry, numbered one past its run's last and stamped from the run's row as it stands: the
/// run's execution, unless the entry names its own (?5); a failure's attempt, one more than its
/// step's (?9) or the body's failures, and in its place on a run's failure the body's failures;
/// and the run's lost leases on a claim of a running run, or on a failure for lost leases (?6). No
/// run, no row; a failure of a step it lacks, no attempt.
const APPEND_JOURNAL: &str = "INSERT INTO journal (run_id, number, kind, at, by, execution,
    attempt, lost_leases, code, lease_until, position, final, due_at, error_code, error_message,
    error_step_position, error_step_name)
    SELECT ?1, (SELECT COALESCE(MAX(number), 0) + 1 FROM journal WHERE run_id = ?1), ?2, ?3, ?4,
    COALESCE(?5, r.execution),
    CASE ?2 WHEN 'step_failed' THEN
        (SELECT failures + 1 FROM steps WHERE run_id = ?1 AND position = ?9)
    WHEN 'body_failed' THEN r.body_failures + 1 WHEN 'failed' THEN r.body_failures ELSE 0 END,
    CASE WHEN (?2 = 'claimed' AND r.status = 'running') OR ?6 THEN r.lost_leases END,
    ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
    FROM runs r WHERE r.id = ?1";

/// A journal entry's columns, then those of its run's and its step's rows that it points at, and
/// the run's ID: a left join, so an entry whose run's row is gone still reads, and fails the read.
const JOURNAL_SQL: &str = "SELECT j.number, j.kind, j.at, j.by, j.execution, j.attempt,     j.lost_leases, j.code, j.lease_until, j.position, j.final, j.due_at, j.error_code,     j.error_message, j.error_step_position, j.error_step_name,     r.sequence, r.function, r.input, r.event_id, r.output, s.name, s.once, s.input, s.output,     r.id     FROM journal j LEFT JOIN runs r ON r.id = j.run_id     LEFT JOIN steps s ON s.run_id = j.run_id AND s.position = j.position     WHERE j.run_id = ?1 AND j.number > ?2 ORDER BY j.number LIMIT ?3";

fn row_journal(r: &rusqlite::Row<'_>) -> rusqlite::Result<JournalEntry> {
    // Any entry, `created` or not: one whose run's row is gone is a store that lost it.
    if r.get::<_, Option<String>>(25)?.is_none() {
        return Err(rusqlite::Error::InvalidColumnType(
            25,
            "id".into(),
            Type::Null,
        ));
    }
    let kind: String = r.get(1)?;
    let execution = r.get(4)?;
    let error = || -> rusqlite::Result<RunError> {
        let (code, message) = error_text(r, 12, 13)?.ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(13, "error_message".into(), Type::Null)
        })?;
        Ok(RunError {
            code,
            message,
            step: step_ref(r, 14)?,
        })
    };
    let kind = match kind.as_str() {
        "created" => JournalKind::Created {
            sequence: r.get(16)?,
            function: r.get(17)?,
            code: r.get(7)?,
            origin: match (r.get::<_, Option<Text<EventId>>>(19)?, r.get(18)?) {
                (Some(id), None) => Origin::Event(id.0),
                (None, Some(input)) => Origin::Input(input),
                _ => {
                    let one = "a run holds its input or its event's ID";
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        19,
                        Type::Text,
                        one.into(),
                    ));
                }
            },
        },
        "claimed" => JournalKind::Claimed {
            execution,
            lease_until: r.get::<_, Millis>(8)?.0,
            lost_leases: r.get(6)?,
        },
        "released" => JournalKind::Released {
            execution,
            due_at: r.get::<_, Millis>(2)?.0,
        },
        "step_began" => JournalKind::StepBegan {
            execution,
            position: r.get(9)?,
            name: r.get(21)?,
            once: r.get(22)?,
            input: r.get(23)?,
        },
        "step_completed" => JournalKind::StepCompleted {
            execution,
            position: r.get(9)?,
            output: r.get(24)?,
        },
        "step_failed" => JournalKind::StepFailed {
            execution,
            position: r.get(9)?,
            error: error()?,
            attempt: r.get(5)?,
            final_failure: r.get(10)?,
            due_at: r.get::<_, Option<Millis>>(11)?.map(|m| m.0),
        },
        "body_failed" => JournalKind::BodyFailed {
            execution,
            error: error()?,
            attempt: r.get(5)?,
            due_at: r.get::<_, Millis>(11)?.0,
        },
        "completed" => JournalKind::Completed {
            execution,
            output: r.get(20)?,
        },
        "failed" => JournalKind::Failed {
            execution,
            error: error()?,
            lost_leases: r.get(6)?,
            body_failures: r.get(5)?,
        },
        _ => return Err(rusqlite::Error::InvalidColumnType(1, kind, Type::Text)),
    };
    Ok(JournalEntry {
        number: r.get(0)?,
        at: r.get::<_, Millis>(2)?.0,
        by: r.get::<_, Text<Emitter>>(3)?.0,
        kind,
    })
}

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
    max_delay_seconds, put_at, put_by FROM functions";

const RUN_FIELDS: &str = "id, sequence, function, code, status, input, event_id, created_at, \
    created_by, due_at, execution, lease_until, lease_seconds, claimed_by, lost_leases, steps, step, \
    output, error_code, error_message, ended_at, error_step_position, error_step_name, body_failures, retry_target";

const RUN_COLUMNS: &str = "id, sequence, function, code, status, input, event_id, created_at, \
    created_by, due_at, execution, lease_until, lease_seconds, claimed_by, lost_leases, steps, step, \
    output, error_code, error_message, ended_at, error_step_position, error_step_name, body_failures, retry_target FROM runs";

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

const STEP_COLUMNS: &str = "position, name, once, input, execution, output, error_code, error_message, failures, error_step_position, error_step_name FROM steps";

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
    })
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
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut triggers = self
            .0
            .prepare("SELECT event_name FROM triggers WHERE function = ?1 ORDER BY event_name")?;
        rows.into_iter()
            .map(|(name, code, attempts, first, max, put_at, put_by)| {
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
                    },
                    put_at,
                    put_by,
                })
            })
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
        let sql = "SELECT COUNT(*) FROM triggers WHERE event_name = ?1 AND function <> ?2";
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
        let sql = "SELECT r.id, r.function FROM start_keys k LEFT JOIN runs r ON r.id = k.run_id \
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

    fn step(&self, run: RunId, position: u32) -> Result<Step, StoreError> {
        let sql = format!("SELECT {STEP_COLUMNS} WHERE run_id = ?1 AND position = ?2");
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
                })
            });
        // No row: a step the run counts is lost, so the read store has failed.
        store_err(step)
    }

    fn triggered(&self, event: &str) -> Result<Vec<(String, String)>, StoreError> {
        store_err((|| {
            let mut rows = self.0.prepare(
                "SELECT f.name, f.code FROM triggers t JOIN functions f ON f.name = t.function
                 WHERE t.event_name = ?1 ORDER BY f.name",
            )?;
            rows.query_map([event], |r| Ok((r.get(0)?, r.get(1)?)))?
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

    fn journal(&self, run: RunId, after: u64, limit: u32) -> Result<Vec<JournalEntry>, StoreError> {
        // A number past every entry's reads none.
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        store_err((|| {
            let mut rows = self.0.prepare(JOURNAL_SQL)?;
            let rows = rows.query_map(params![run.to_string(), after, limit], row_journal)?;
            rows.collect()
        })())
    }
}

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

    #[test]
    fn retry_updates_find_only_the_run_and_its_step_by_primary_key() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        for (sql, expected) in [
            (
                RETRY_STEP,
                "SEARCH steps USING INDEX sqlite_autoindex_steps_1 (run_id=? AND position=?)",
            ),
            (
                RETRY_RUN,
                "SEARCH runs USING INDEX sqlite_autoindex_runs_1 (id=?)",
            ),
            (
                RECORD_TERMINAL_REPORT,
                "SEARCH runs USING INDEX sqlite_autoindex_runs_1 (id=?)",
            ),
        ] {
            let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let values = std::iter::repeat_n(rusqlite::types::Null, plan.parameter_count());
            let steps = plan
                .query_map(params_from_iter(values), |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(steps, [expected], "{sql}");
        }
    }
}

#[cfg(test)]
mod contract_tests;
