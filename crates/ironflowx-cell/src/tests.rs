//! The tests of invariants.md, through `Ledger`.

mod execution_model;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use ironflowx_core::{ContentType, Emitter, EnvRef, ErrorKind, EventId, SubmitAs, Timestamp};
use ironflowx_events::{Emit, Event, ItemOutcome, Submission as Events};
use segment_log_core::{ExpectedRevision, NewRecord, Options, SegmentLog, Submit};

use crate::record::Entries;
use crate::store::ReadStore;
use crate::{
    JournalEntry, JournalPage, Ledger, LedgerState, ManualClock, OpenError, Outcome, ReadError,
    Submission, SubmitError, new_env_ref, record,
};

const T: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

fn clock() -> ManualClock {
    ManualClock::new(Timestamp::from_millis(T))
}

/// What the tests submit as, unless one names another embedder.
fn embedder() -> SubmitAs {
    SubmitAs::embedder("ledger-tests").unwrap()
}

/// How those submissions read back.
fn emitter() -> Emitter {
    "embedder:ledger-tests".parse().unwrap()
}

async fn open(dir: &Path, env: EnvRef) -> Ledger {
    Ledger::open(dir, env, clock()).await.expect("opens")
}

fn named(name: &str) -> Emit {
    Emit {
        name: name.into(),
        ..Emit::default()
    }
}

fn keyed(name: &str, key: &str) -> Emit {
    Emit {
        idempotency_key: Some(key.into()),
        ..named(name)
    }
}

/// The outcomes of a submission of events.
fn items(outcome: Outcome) -> Vec<ItemOutcome> {
    match outcome {
        Outcome::Events(items) => items,
        Outcome::Execution(o) => panic!("events answered {o:?}"),
    }
}

/// A record of events and no execution entry, encoded.
fn events(
    token: ironflowx_core::IncarnationToken,
    id: uuid::Uuid,
    emitted_by: &Emitter,
    record: &ironflowx_events::Record,
) -> Vec<u8> {
    let entries = Entries {
        record: record.clone(),
        execution: Vec::new(),
    };
    record::entries(token, id, emitted_by, &entries)
}

async fn outcome(ledger: &Ledger, emit: Emit) -> Result<ItemOutcome, SubmitError> {
    let committed = ledger
        .submit(Submission::Events(Events::Emit(emit)), embedder())
        .await?;
    let [outcome] = <[_; 1]>::try_from(items(committed.outcome)).expect("one outcome per emit");
    Ok(outcome)
}

async fn emit(ledger: &Ledger, emit: Emit) -> Result<EventId, SubmitError> {
    match outcome(ledger, emit).await? {
        ItemOutcome::New(id) | ItemOutcome::Duplicate(id) => Ok(id),
        refused @ ItemOutcome::Refused(_) => panic!("an emit answered {refused:?}"),
    }
}

async fn get(ledger: &Ledger, id: EventId) -> Result<Event, ReadError> {
    ledger.get_event(&id.to_string()).await
}

async fn all(ledger: &Ledger) -> Result<Vec<Event>, ReadError> {
    ledger
        .list_events(200.try_into().ok(), None, None)
        .await
        .map(|p| p.events)
}

/// The event rows as a client sees them.
async fn names(ledger: &Ledger) -> Vec<String> {
    all(ledger)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect()
}

#[tokio::test]
async fn a_read_waits_for_a_held_fold_then_finds_the_event() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    // The very first event of a fresh ledger, then a later one.
    for name in ["first", "second"] {
        ledger.hold_fold();
        let id = emit(&ledger, named(name)).await.unwrap();
        let read = async { (get(&ledger, id).await, all(&ledger).await) };
        tokio::pin!(read);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut read)
                .await
                .is_err(),
            "the read waits for the fold"
        );
        ledger.release_fold();
        let (event, page) = read.await;
        assert_eq!(event.unwrap().name, name);
        assert_eq!(page.unwrap()[0].id, id);
    }
}

#[tokio::test]
async fn event_time_follows_the_clock_and_never_goes_back() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let time = async |ledger: &Ledger| {
        let id = emit(ledger, named("tick")).await.unwrap();
        get(ledger, id).await.unwrap().time.as_millis()
    };
    assert_eq!(time(&ledger).await, T);
    clock.step(HOUR);
    assert_eq!(time(&ledger).await, T + HOUR);
    clock.step(-2 * HOUR);
    assert_eq!(time(&ledger).await, T + HOUR);
    ledger.close().await;
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(time(&ledger).await, T + HOUR);
}

#[tokio::test]
async fn every_event_of_one_batch_carries_the_record_time() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    let batch = Submission::Events(Events::Batch(vec![named("a"), named("b")]));
    ledger.submit(batch, embedder()).await.unwrap();
    let times: Vec<_> = all(&ledger).await.unwrap().iter().map(|e| e.time).collect();
    assert_eq!(times, [Timestamp::from_millis(T); 2]);
}

#[tokio::test]
async fn replaying_folds_each_record_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    for name in ["a", "b", "c"] {
        emit(&ledger, keyed(name, name)).await.unwrap();
    }
    let before = all(&ledger).await.unwrap();
    // Feed records at or below the applied position again.
    {
        let mut conn = ledger.store.lock().unwrap();
        let applied = crate::store::applied(&conn).unwrap();
        let mut record = ironflowx_events::Record {
            time: Timestamp::from_millis(T),
            events: vec![],
        };
        for offset in 0..applied {
            // An event no row holds: folding it would add one.
            record.events = vec![ironflowx_events::NewEvent {
                content_type: None,
                sequence: 100 + offset,
                id: uuid::Uuid::now_v7().to_string().parse().unwrap(),
                name: "again".into(),
                data: b"null".to_vec(),
                metadata: None,
                version: 1,
                idempotency_key: None,
            }];
            let id = uuid::Uuid::now_v7();
            let entries = Entries {
                record: record.clone(),
                execution: Vec::new(),
            };
            let again = Some((id, &entries, &emitter()));
            crate::store::apply(&mut conn, offset, again, false).unwrap();
            assert_eq!(crate::store::applied(&conn).unwrap(), applied);
        }
    }
    assert_eq!(all(&ledger).await.unwrap(), before);
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(all(&ledger).await.unwrap(), before);
    assert_eq!(emit(&ledger, keyed("x", "a")).await.unwrap(), before[2].id);
}

#[tokio::test]
async fn a_restart_keeps_every_acknowledged_event() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    emit(&ledger, named("a")).await.unwrap();
    emit(&ledger, named("b")).await.unwrap();
    ledger.close().await;
    let ledger = open(dir.path(), env).await;
    assert_eq!(names(&ledger).await, ["b", "a"]);
}

#[tokio::test]
async fn another_incarnation_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    open(dir.path(), env).await.close().await;
    let same_id: EnvRef = format!("{}.{}", env.id(), new_env_ref().token())
        .parse()
        .unwrap();
    for other in [same_id, new_env_ref()] {
        let err = Ledger::open(dir.path(), other, clock()).await.err();
        assert!(matches!(err, Some(OpenError::WrongIncarnation)), "{err:?}");
    }
}

#[tokio::test]
async fn a_genesis_of_another_format_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    {
        let log = SegmentLog::open(dir.path().join("log"), Options::default()).unwrap();
        let mut genesis = record::genesis(env);
        genesis[1..3].copy_from_slice(&(record::FORMAT + 1).to_le_bytes());
        append(&log, ExpectedRevision::Empty, genesis);
    }
    let err = Ledger::open(dir.path(), env, clock()).await.err();
    assert!(matches!(err, Some(OpenError::Format)), "{err:?}");
}

#[tokio::test]
async fn a_later_record_with_another_token_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    open(dir.path(), env).await.close().await;
    {
        let log = SegmentLog::open(dir.path().join("log"), Options::default()).unwrap();
        let revision = log.stream_head(b"events").unwrap().revision;
        let record = ironflowx_events::Record {
            time: Timestamp::from_millis(T),
            events: vec![],
        };
        let foreign = events(
            new_env_ref().token(),
            uuid::Uuid::now_v7(),
            &emitter(),
            &record,
        );
        append(&log, ExpectedRevision::At(revision), foreign);
    }
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let err = Ledger::open(dir.path(), env, clock()).await.err();
    assert!(matches!(err, Some(OpenError::Corrupt)), "{err:?}");
}

#[tokio::test]
async fn a_later_record_that_does_not_decode_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    open(dir.path(), env).await.close().await;
    {
        let log = SegmentLog::open(dir.path().join("log"), Options::default()).unwrap();
        let revision = log.stream_head(b"events").unwrap().revision;
        append(&log, ExpectedRevision::At(revision), vec![0xFF]);
    }
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let err = Ledger::open(dir.path(), env, clock()).await.err();
    assert!(matches!(err, Some(OpenError::Corrupt)), "{err:?}");
}

#[tokio::test]
async fn a_log_without_a_genesis_record_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    {
        let log = SegmentLog::open(dir.path().join("log"), Options::default()).unwrap();
        let record = ironflowx_events::Record {
            time: Timestamp::from_millis(T),
            events: vec![],
        };
        append(
            &log,
            ExpectedRevision::Empty,
            events(env.token(), uuid::Uuid::now_v7(), &emitter(), &record),
        );
    }
    let err = Ledger::open(dir.path(), env, clock()).await.err();
    assert!(matches!(err, Some(OpenError::Corrupt)), "{err:?}");
    // To an open that asks for a ledger already there, one without its genesis record is not it.
    let err = Ledger::open_existing_blocking(dir.path(), env, clock()).err();
    assert!(matches!(err, Some(OpenError::Missing)), "{err:?}");
}

#[tokio::test]
async fn an_empty_ledger_reopens_after_its_read_store_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    open(dir.path(), env).await.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert!(all(&ledger).await.unwrap().is_empty());
    emit(&ledger, named("a")).await.unwrap();
}

#[tokio::test]
async fn a_read_store_of_another_incarnation_is_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    emit(&ledger, named("mine")).await.unwrap();
    ledger.close().await;
    // Swap in the read store of another directory.
    let other = tempfile::tempdir().unwrap();
    let ledger = open(other.path(), new_env_ref()).await;
    emit(&ledger, named("theirs")).await.unwrap();
    ledger.close().await;
    std::fs::copy(other.path().join("read.db"), dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(names(&ledger).await, ["mine"]);
}

#[tokio::test]
async fn a_read_store_with_damaged_tables_is_rebuilt() {
    // With something to replay, and with nothing: `meta` agrees with the genesis record
    // either way.
    for damage in [
        "DROP TABLE events; UPDATE meta SET applied = 1",
        "DROP TABLE events",
        "DROP TABLE event_idempotency",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        let id = emit(&ledger, keyed("a", "k")).await.unwrap();
        ledger.close().await;
        let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
        conn.execute_batch(damage).unwrap();
        drop(conn);
        let ledger = open(dir.path(), env).await;
        assert_eq!(names(&ledger).await, ["a"], "{damage}");
        let retry = outcome(&ledger, keyed("b", "k")).await.unwrap();
        assert_eq!(retry, ItemOutcome::Duplicate(id), "{damage}");
    }
}

/// An event's content type reads back as folded, from a store rebuilt from the log, and from a
/// store of the schema before content types, which is rebuilt rather than read without it.
#[tokio::test]
async fn a_content_type_survives_the_log_and_every_rebuild() {
    let streamed = Emit {
        data: Some(b"data: hi\n\n".to_vec()),
        content_type: Some(ContentType::EventStream),
        ..named("llm.streamed")
    };
    let json = Emit {
        data: Some(b"{}".to_vec()),
        ..named("order.placed")
    };
    for damage in [
        None,
        Some("DELETE"),
        Some("ALTER TABLE events DROP COLUMN content_type"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        let streamed_id = emit(&ledger, streamed.clone()).await.unwrap();
        let json_id = emit(&ledger, json.clone()).await.unwrap();
        ledger.close().await;
        let db = dir.path().join("read.db");
        match damage {
            None => {}
            Some("DELETE") => std::fs::remove_file(&db).unwrap(),
            Some(sql) => rusqlite::Connection::open(&db)
                .unwrap()
                .execute_batch(sql)
                .unwrap(),
        }
        let ledger = open(dir.path(), env).await;
        let event = get(&ledger, streamed_id).await.unwrap();
        assert_eq!(
            event.content_type,
            Some(ContentType::EventStream),
            "{damage:?}"
        );
        assert_eq!(event.data, b"data: hi\n\n", "{damage:?}");
        assert_eq!(
            get(&ledger, json_id).await.unwrap().content_type,
            None,
            "{damage:?}"
        );
        ledger.close().await;
    }
}

/// OPR-2, OPR-3: runs in every 0.4 state keep their journals, entry for entry, through a store
/// rebuilt from the log, deleted, or of the schema before the journal, which is rebuilt rather than
/// read without it (O19); reading the journals appends nothing.
#[tokio::test]
async fn a_journal_survives_every_rebuild_and_its_read_appends_nothing() {
    use ironflowx_execution::Command;
    let lease = |run: ironflowx_core::RunId| format!("{run}.1");
    let begin = |run, position, name: &str| Command::BeginStep {
        lease: lease(run),
        position,
        name: name.into(),
        once: false,
        input: Some(b"[ 1 ]".to_vec()),
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let fail = |run, final_failure| Command::FailStep {
        lease: lease(run),
        position: 1,
        code: Some("declined".into()),
        message: "declined".into(),
        final_failure,
        retry_after_seconds: None,
    };
    for damage in [
        None,
        Some("DELETE"),
        Some("DROP TABLE journal"),
        // A column the read returns.
        Some("ALTER TABLE journal DROP COLUMN error_step_name"),
        // Without the marker, and a journal it would show is behind: kept, it would read wrong.
        Some(
            "ALTER TABLE meta DROP COLUMN journaled;
             DELETE FROM journal WHERE rowid = (SELECT MAX(rowid) FROM journal)",
        ),
        // A writer before the journal folded the last record: `applied` moved, the journal did not.
        Some(
            "DELETE FROM journal WHERE rowid = (SELECT MAX(rowid) FROM journal);
             UPDATE meta SET journaled = journaled - 1",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        execute(&ledger, put("charge", "v1", &[])).await.unwrap();
        let mut runs = Vec::new();
        // Completed, failed, queued for a retry, running, and released.
        for end in 0..5 {
            let run = started(&ledger, "charge").await;
            assert_eq!(claim_of(&ledger, &["charge@v1"]).await, Some(run));
            execute(&ledger, begin(run, 1, "pay")).await.unwrap();
            let cmds = match end {
                0 => vec![
                    Command::CompleteStep {
                        lease: lease(run),
                        position: 1,
                        output: Some(br#"{"id":  7}"#.to_vec()),
                    },
                    Command::Complete {
                        lease: lease(run),
                        steps: 1,
                        output: None,
                    },
                ],
                1 => vec![
                    fail(run, true),
                    Command::FailRun {
                        lease: lease(run),
                        failed_step: Some(1),
                        code: None,
                        message: None,
                        final_failure: None,
                        retry_after_seconds: None,
                    },
                ],
                2 => vec![fail(run, false)],
                3 => vec![],
                _ => vec![Command::Release { lease: lease(run) }],
            };
            for cmd in cmds {
                execute(&ledger, cmd).await.unwrap();
            }
            runs.push(run.to_string());
        }
        let mut journals = Vec::new();
        for run in &runs {
            journals.push(whole_journal(&ledger, run, 1).await);
        }
        let lengths: Vec<usize> = journals.iter().map(Vec::len).collect();
        assert_eq!(lengths, [5, 5, 4, 3, 4], "{damage:?}");
        ledger.close().await;
        let watermark = log_records(dir.path()).1;
        let ledger = open(dir.path(), env).await;
        for run in &runs {
            whole_journal(&ledger, run, 200).await;
        }
        ledger.close().await;
        assert_eq!(
            log_records(dir.path()).1,
            watermark,
            "a journal read appends nothing"
        );
        let db = dir.path().join("read.db");
        match damage {
            // An undamaged store is kept, not rebuilt: the sentinel survives the open.
            None => rusqlite::Connection::open(&db)
                .unwrap()
                .execute_batch("CREATE TABLE sentinel (x)")
                .unwrap(),
            Some("DELETE") => std::fs::remove_file(&db).unwrap(),
            Some(sql) => rusqlite::Connection::open(&db)
                .unwrap()
                .execute_batch(sql)
                .unwrap(),
        }
        let ledger = open(dir.path(), env).await;
        for (run, journal) in runs.iter().zip(&journals) {
            let read = whole_journal(&ledger, run, 200).await;
            assert_eq!(&read, journal, "{damage:?}");
        }
        ledger.close().await;
        let sentinel = "SELECT count(*) FROM sqlite_master WHERE name = 'sentinel'";
        let conn = rusqlite::Connection::open(&db).unwrap();
        let kept: u64 = conn.query_row(sentinel, [], |r| r.get(0)).unwrap();
        assert_eq!(kept, u64::from(damage.is_none()), "{damage:?}: kept");
    }
}

/// A journal whose run's row is gone is a store that lost it: the read fails, not `NotFound`.
/// With no entries either, the run is unknown. An entry that does not read fails the read too,
/// rather than leaving the page short.
#[tokio::test]
async fn a_journal_without_its_run_fails_the_read() {
    for (damage, lost) in [
        ("UPDATE journal SET kind = 'lost'", true),
        ("DELETE FROM runs", true),
        ("DELETE FROM runs; DELETE FROM journal", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        execute(&ledger, put("charge", "v1", &[])).await.unwrap();
        let run = started(&ledger, "charge").await.to_string();
        ledger.close().await;
        let db = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
        db.execute_batch(damage).unwrap();
        drop(db);
        let ledger = open(dir.path(), env).await;
        let read = ledger.get_run_journal(&run, None, None, None).await;
        if lost {
            assert!(
                matches!(read, Err(ReadError::Unavailable)),
                "{damage}: {read:?}"
            );
        } else {
            let not_found =
                matches!(&read, Err(ReadError::Refused(r)) if r.kind() == ErrorKind::NotFound);
            assert!(not_found, "{damage}: {read:?}");
        }
        ledger.close().await;
    }
}

/// Every entry of the run's journal, read page by page, `limit` at a time.
async fn whole_journal(ledger: &Ledger, run: &str, limit: u32) -> Vec<JournalEntry> {
    let limit = std::num::NonZeroU32::new(limit);
    let (mut entries, mut cursor) = (Vec::new(), None::<String>);
    loop {
        let page = ledger.get_run_journal(run, None, limit, cursor.as_deref());
        let page = page.await.unwrap();
        entries.extend(page.entries);
        match page.next {
            Some(next) => cursor = Some(next),
            None => return entries,
        }
    }
}

/// A run of "charge", with `input`, claimed, whose steps each complete with a JSON string of
/// the bytes given; then one more step, begun with no input and completed with `"a"`.
async fn journaled(ledger: &Ledger, input: &[u8], outputs: &[usize]) -> ironflowx_core::RunId {
    use ironflowx_execution::Command;
    let ironflowx_execution::Outcome::RunStarted { run, .. } =
        execute(ledger, start_with("charge", Some(input), None))
            .await
            .unwrap()
    else {
        panic!("a start");
    };
    assert_eq!(claim_of(ledger, &["charge@v1"]).await, Some(run));
    let lease = format!("{run}.1");
    let begin = |position| Command::BeginStep {
        lease: lease.clone(),
        position,
        name: format!("s{position}"),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let mut position = 0;
    for &bytes in outputs.iter().chain([&3]) {
        position += 1;
        execute(ledger, begin(position)).await.unwrap();
        let output = format!("\"{}\"", "a".repeat(bytes - 2)).into_bytes();
        let complete = Command::CompleteStep {
            lease: lease.clone(),
            position,
            output: Some(output),
        };
        execute(ledger, complete).await.unwrap();
    }
    run
}

fn page_numbers(page: &JournalPage) -> Vec<u32> {
    page.entries.iter().map(|e| e.number).collect()
}

/// A page stops before its payloads pass 3 MiB: of a run's 1-byte input and six outputs of the
/// most a step's output may be, the last entry of exactly 3 MiB is on the page, with the begin
/// after it, which carries none, and not the 3-byte output after that; a byte more, and the page
/// stops before the sixth output. No entry is
/// over 3 MiB alone: a step's output is at most 512 KiB (`MAX_DATA_BYTES`), so the tables
/// contract suite checks that case.
#[tokio::test]
async fn a_journal_page_stops_before_3_mib_of_payload() {
    use ironflowx_core::limits::MAX_DATA_BYTES;
    assert_eq!(6 * MAX_DATA_BYTES, 3 * 1024 * 1024);
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    // 1 created, 2 claimed, then 3 to 14 the six steps, 15 and 16 the seventh.
    let mut outputs = [MAX_DATA_BYTES; 6];
    outputs[0] -= 1;
    let exact = journaled(&ledger, b"1", &outputs).await.to_string();
    outputs[0] += 1;
    let over = journaled(&ledger, b"1", &outputs).await.to_string();
    for (run, last) in [(exact, 15), (over, 13)] {
        let page = ledger
            .get_run_journal(&run, None, None, None)
            .await
            .unwrap();
        assert_eq!(page_numbers(&page), (1..=20.min(last)).collect::<Vec<_>>());
        let limit = std::num::NonZeroU32::new(200);
        let page = ledger
            .get_run_journal(&run, None, limit, None)
            .await
            .unwrap();
        assert_eq!(
            page_numbers(&page),
            (1..=last).collect::<Vec<_>>(),
            "{last}"
        );
        let rest = ledger.get_run_journal(&run, None, limit, page.next.as_deref());
        let rest = rest.await.unwrap();
        let expected: Vec<u32> = (last + 1..=16).collect();
        assert_eq!((page_numbers(&rest), rest.next), (expected, None), "{last}");
    }
    ledger.close().await;
}

/// 1, 20, 200 and 201 as a limit, of a run's 204 entries; a cursor from another incarnation,
/// from another run, or that does not decode, is `Invalid` with no reason. 0 cannot be a limit
/// here: the door refuses it (`ironflowx-proto`'s wire tests).
#[tokio::test]
async fn a_journal_page_has_its_limit_and_this_runs_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = journaled(&ledger, b"1", &[3; 100]).await.to_string();
    let other = journaled(&ledger, b"1", &[3; 10]).await.to_string();
    for (limit, first) in [(1, 1), (20, 20), (200, 200), (201, 200)] {
        let limit = std::num::NonZeroU32::new(limit);
        let page = ledger
            .get_run_journal(&run, None, limit, None)
            .await
            .unwrap();
        assert_eq!(page_numbers(&page), (1..=first).collect::<Vec<_>>());
        let next = page.next.expect("an entry is left");
        assert_eq!(next, format!("{}.{run}.{first}", env.token()));
        let rest = ledger
            .get_run_journal(&run, None, limit, Some(&next))
            .await
            .unwrap();
        assert_eq!(rest.entries[0].number, first + 1, "{limit:?}");
        let theirs = ledger
            .get_run_journal(&other, None, None, Some(&next))
            .await;
        let elsewhere = format!("{}.{run}.{first}", new_env_ref().token());
        let elsewhere = ledger
            .get_run_journal(&run, None, None, Some(&elsewhere))
            .await;
        for read in [theirs, elsewhere] {
            let Err(ReadError::Refused(r)) = read else {
                panic!("read: {read:?}");
            };
            assert_eq!(
                (r.kind(), r.message(), r.reason()),
                (ErrorKind::Invalid, "invalid cursor", None)
            );
        }
    }
    for cursor in ["", "x", &format!("{}.{run}.x", env.token())] {
        let read = ledger.get_run_journal(&run, None, None, Some(cursor)).await;
        let Err(ReadError::Refused(r)) = read else {
            panic!("{cursor:?} read: {read:?}");
        };
        assert_eq!(
            (r.kind(), r.reason()),
            (ErrorKind::Invalid, None),
            "{cursor:?}"
        );
    }
    ledger.close().await;
}

/// A damaged row fails the page that holds its entry, not the page before: the read asks the
/// budget before it reads an entry or its step, so it never reads the one that ends a page.
#[tokio::test]
async fn a_damaged_entry_fails_only_its_page() {
    use ironflowx_execution::Command;
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, Some(run));
    let begin = Command::BeginStep {
        lease: format!("{run}.1"),
        position: 1,
        name: "pay".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin).await.unwrap();
    let run = run.to_string();
    ledger.close().await;
    // The `claimed` entry, 2, loses its lease's deadline; the step that `step_began`, 3, points
    // at has a `once` that is no boolean.
    for (damage, limit) in [
        ("UPDATE journal SET lease_until = NULL WHERE number = 2", 1),
        ("UPDATE steps SET once = 'x'", 2),
    ] {
        let db = tempfile::NamedTempFile::new().unwrap();
        std::fs::copy(dir.path().join("read.db"), db.path()).unwrap();
        let conn = rusqlite::Connection::open(db.path()).unwrap();
        conn.execute_batch(damage).unwrap();
        let read = |cursor: Option<&str>| {
            ironflowx_execution::get_run_journal(
                &ReadStore(&conn),
                env.token(),
                &run,
                None,
                std::num::NonZeroU32::new(limit),
                cursor,
            )
        };
        let first = read(None).unwrap();
        assert_eq!(
            page_numbers(&first),
            (1..=limit).collect::<Vec<_>>(),
            "{damage}"
        );
        let next = first.next.expect("an entry is left");
        let second = read(Some(&next));
        assert!(
            matches!(second, Err(ironflowx_execution::Error::Store(_))),
            "{damage}: {second:?}"
        );
    }
}

/// The same of each execution table: a store that lacks one, or a column one is read by, is
/// rebuilt, and answers as before.
#[tokio::test]
async fn a_read_store_without_an_execution_table_is_rebuilt() {
    use ironflowx_execution::{Begun, Command, Outcome as Answer};
    for damage in [
        "DROP TABLE functions",
        "DROP TABLE function_triggers",
        "DROP TABLE runs",
        "DROP TABLE steps",
        "DROP TABLE carried_step_origins",
        "DROP TABLE journal_related",
        "DROP TABLE run_start_keys",
        // A store made before the relabel: its runs lack the mark, its journal a relabel's fields.
        "ALTER TABLE runs DROP COLUMN relabelled",
        "ALTER TABLE journal DROP COLUMN from_code",
        "ALTER TABLE journal DROP COLUMN ended",
        // A store made before the sleep: its steps lack the due time, and its journal's links
        // table has 0.5's name.
        "ALTER TABLE steps DROP COLUMN sleep_until",
        "ALTER TABLE journal_related RENAME TO journal_links",
        // A store made before run timeouts: no timeout or deadline column, and its start keys'
        // table has the sleep's name.
        "ALTER TABLE functions DROP COLUMN run_timeout_seconds",
        "DROP INDEX runs_by_deadline; ALTER TABLE runs DROP COLUMN deadline",
        "ALTER TABLE run_start_keys RENAME TO start_keys",
        // One a writer before 0.6.0 made, with `triggers` (D182).
        "ALTER TABLE function_triggers RENAME TO triggers",
        // One a writer before the relabel made, with `idempotency`.
        "ALTER TABLE event_idempotency RENAME TO idempotency",
        // A column a lookup reads but does not return.
        "ALTER TABLE steps RENAME COLUMN run_id TO lost",
        "ALTER TABLE run_start_keys RENAME COLUMN run_id TO lost",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        // A run timeout, so a rebuild that lost the deadline or the timeout reads differently.
        let Command::PutFunction(mut timed) = put("charge", "v1", &["order.placed"]) else {
            unreachable!()
        };
        timed.run_timeout_seconds = Some(60);
        execute(&ledger, Command::PutFunction(timed)).await.unwrap();
        let run = started(&ledger, "charge").await;
        claim_of(&ledger, &["charge@v1"]).await.unwrap();
        let begin = Command::BeginStep {
            lease: format!("{run}.1"),
            position: 1,
            name: "reserve".into(),
            once: false,
            input: None,
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        };
        execute(&ledger, begin.clone()).await.unwrap();
        let keyed = start_with("charge", None, Some("k-1"));
        let Ok(Answer::RunStarted { run: first, .. }) = execute(&ledger, keyed.clone()).await
        else {
            panic!("a keyed start");
        };
        let function = ledger.get_function("charge").await.unwrap();
        let read = ledger.get_run(&run.to_string()).await.unwrap();
        assert_eq!(
            read.deadline,
            Some(Timestamp::from_millis(T + 60_000)),
            "{read:?}"
        );
        ledger.close().await;
        let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
        conn.execute_batch(damage).unwrap();
        drop(conn);
        let ledger = open(dir.path(), env).await;
        assert_eq!(
            ledger.get_function("charge").await.unwrap(),
            function,
            "{damage}"
        );
        assert_eq!(
            ledger.get_run(&run.to_string()).await.unwrap(),
            read,
            "{damage}"
        );
        let open_step = Answer::StepBegun(Begun::Run {
            attempt: 1,
            timeout_at: None,
        });
        assert_eq!(
            execute(&ledger, begin).await.unwrap(),
            open_step,
            "{damage}"
        );
        let again = Answer::RunStarted {
            run: first,
            duplicate: true,
        };
        assert_eq!(execute(&ledger, keyed).await.unwrap(), again, "{damage}");
        ledger.close().await;
    }
}

/// Runs of "charge" in each state: completed, failed, queued for a retry, running with a step
/// open, and queued, in that order.
async fn every_state(ledger: &Ledger) -> Vec<ironflowx_core::RunId> {
    use ironflowx_execution::Command;
    execute(ledger, put("charge", "v1", &[])).await.unwrap();
    let mut runs = Vec::new();
    let begin = |run| Command::BeginStep {
        lease: format!("{run}.1"),
        position: 1,
        name: "pay".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let fail_body = |run, final_failure| Command::FailRun {
        lease: format!("{run}.1"),
        failed_step: None,
        code: None,
        message: Some("no".into()),
        final_failure: Some(final_failure),
        retry_after_seconds: None,
    };
    for state in 0..5 {
        let run = started(ledger, "charge").await;
        runs.push(run);
        if state == 4 {
            break;
        }
        assert_eq!(claim_of(ledger, &["charge@v1"]).await, Some(run));
        let cmd = match state {
            0 => Command::Complete {
                lease: format!("{run}.1"),
                steps: 0,
                output: None,
            },
            1 => fail_body(run, true),
            2 => fail_body(run, false),
            _ => begin(run),
        };
        execute(ledger, cmd).await.unwrap();
    }
    runs
}

/// The explanations of `runs`, each with the time it was explained at.
async fn explanations(
    ledger: &Ledger,
    runs: &[ironflowx_core::RunId],
) -> Vec<(crate::Explanation, Timestamp)> {
    let mut all = Vec::new();
    for run in runs {
        all.push(ledger.explain(&run.to_string()).await.unwrap());
    }
    all
}

/// OPR-3, OPR-12: looking an event up by its idempotency key, an unknown key, its ID or its name
/// appends nothing; the key finds the event its emit made.
#[tokio::test]
async fn an_event_lookup_appends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = Ledger::open(dir.path(), env, clock()).await.unwrap();
    let id = emit(&ledger, keyed("order.placed", "ord-7")).await.unwrap();
    // Another event, so a lookup that finds the wrong one, or every one, is seen.
    emit(&ledger, keyed("order.shipped", "ord-9"))
        .await
        .unwrap();
    ledger.close().await;
    let (_, before) = log_records(dir.path());
    let ledger = Ledger::open(dir.path(), env, clock()).await.unwrap();
    let by_id = get(&ledger, id).await.unwrap();
    assert_eq!(by_id.id, id, "an ID finds its event");
    let found = ledger.get_event_by_key("ord-7").await.unwrap();
    assert_eq!(found, by_id, "a key finds its event");
    let unknown = ledger.get_event_by_key("ord-8").await;
    assert!(
        matches!(unknown, Err(ReadError::Refused(r)) if r.kind() == ErrorKind::NotFound),
        "an unknown key finds nothing"
    );
    let named = ledger
        .list_events(None, None, Some("order.placed"))
        .await
        .unwrap();
    assert_eq!(named.events, [found], "a name finds its events");
    ledger.close().await;
    assert_eq!(
        log_records(dir.path()).1,
        before,
        "an event lookup appended nothing"
    );
}

/// OPR-3, OPR-4, OPR-11: explaining every run twice at one time answers the same and appends
/// nothing; a read store rebuilt from the log explains every run the same, with the clock and
/// the open's time held; an unknown run is not found.
#[tokio::test]
async fn an_explanation_is_committed_state() {
    use ironflowx_core::Clock;
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let runs = every_state(&ledger).await;
    ledger.close().await;
    let (_, before) = log_records(dir.path());
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let first = explanations(&ledger, &runs).await;
    let reasons: Vec<_> = first.iter().map(|(e, _)| e.reason.as_str()).collect();
    assert_eq!(
        reasons,
        [
            "completed",
            "failed",
            "retry_delay",
            "leased",
            "waiting_for_claim"
        ]
    );
    assert!(
        first.iter().all(|(_, at)| *at == clock.now()),
        "explained now"
    );
    assert_eq!(explanations(&ledger, &runs).await, first);
    let unknown = ledger.explain("0190b5f0-0000-7000-8000-000000000999").await;
    assert!(matches!(unknown, Err(ReadError::Refused(r)) if r.kind() == ErrorKind::NotFound));
    ledger.close().await;
    assert_eq!(
        log_records(dir.path()).1,
        before,
        "explaining appended nothing"
    );
    // The clock stands still, so the reopen's time is the first open's.
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(explanations(&ledger, &runs).await, first, "rebuilt");
    ledger.close().await;
}

/// OPR-11: a reopen starts every lease's length again, so a run that read `lease_lapsed` reads
/// `leased` after it, until the open's time plus its lease's length, and `lease_lapsed` from
/// then, as a claim would find; every other run explains the same.
#[tokio::test]
async fn a_reopen_holds_a_lapsed_lease_again_for_its_length() {
    use crate::Reason;
    use ironflowx_core::Clock;
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let runs = every_state(&ledger).await;
    let held = runs[3];
    // The default lease is 60 seconds; past its deadline, it has lapsed.
    clock.step(61_000);
    let before = explanations(&ledger, &runs).await;
    let Reason::LeaseLapsed { lease_until, .. } = before[3].0.reason.clone() else {
        panic!("lapsed: {:?}", before[3]);
    };
    ledger.close().await;
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let opened = clock.now();
    let after = explanations(&ledger, &runs).await;
    assert_eq!(
        after[3].0.reason,
        Reason::Leased {
            execution: 1,
            held_by: emitter(),
            lease_until,
            step: Some(ironflowx_execution::StepRef {
                position: 1,
                name: "pay".into()
            }),
            step_deadline: None,
        },
        "held again by the reopen"
    );
    // Every other run explains the same, but that the held run is now counted on its label.
    let others = |all: &[(crate::Explanation, Timestamp)], held: u64| {
        let mut all = all.to_vec();
        all.remove(3);
        for (e, _) in &mut all {
            if let Reason::WaitingForClaim {
                leased_on_label, ..
            } = &mut e.reason
            {
                assert_eq!(*leased_on_label, held);
                *leased_on_label = 0;
            }
        }
        all
    };
    assert_eq!(others(&after, 1), others(&before, 0));
    clock.step(59_999);
    let one = explanations(&ledger, &[held]).await;
    assert_eq!(one[0].0.reason.as_str(), "leased", "a millisecond before");
    clock.step(1);
    let one = explanations(&ledger, &[held]).await;
    let Reason::LeaseLapsed { claimable_at, .. } = one[0].0.reason else {
        panic!("lapsed: {one:?}");
    };
    assert_eq!(claimable_at.as_millis(), opened.as_millis() + 60_000);
    ledger.close().await;
}

#[tokio::test]
async fn a_panicking_query_fails_the_ledger_and_reopen_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    emit(&ledger, named("a")).await.unwrap();
    let answer = ledger
        .read(
            |_| -> Result<(), ironflowx_events::Error<crate::store::StoreError>> {
                panic!("a query bug")
            },
        )
        .await;
    assert_eq!(answer, Err(ReadError::Unavailable));
    assert_eq!(all(&ledger).await.unwrap_err(), ReadError::Unavailable);
    assert_eq!(
        emit(&ledger, named("b")).await.unwrap_err(),
        SubmitError::Unavailable
    );
    ledger.close().await;
    let ledger = open(dir.path(), env).await;
    assert_eq!(names(&ledger).await, ["a"]);
}

#[tokio::test]
async fn a_cursor_past_every_sequence_lists_from_the_newest() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    emit(&ledger, named("a")).await.unwrap();
    let cursor = format!("{}.{}", env.token(), u64::MAX);
    let page = ledger
        .read(move |v| ironflowx_events::list_events(v, env.token(), None, Some(&cursor), None))
        .await
        .unwrap();
    assert_eq!(page.events.len(), 1);
}

fn store_message(e: ironflowx_events::Error<crate::store::StoreError>) -> String {
    match e {
        ironflowx_events::Error::Store(e) => e.to_string(),
        ironflowx_events::Error::Refused(r) => panic!("refused: {r:?}"),
    }
}

#[tokio::test]
async fn a_page_of_events_reads_no_event_past_its_end() {
    // Ten events of 512 KiB, their metadata included, so six are 3 MiB exactly; or the newest is
    // a byte larger.
    for (metadata, larger, limit, first, second, third) in [
        (
            "",
            0,
            None,
            vec![10, 9, 8, 7, 6, 5],
            vec![4, 3, 2, 1],
            false,
        ),
        (
            "{}",
            0,
            None,
            vec![10, 9, 8, 7, 6, 5],
            vec![4, 3, 2, 1],
            false,
        ),
        (
            "{}",
            1,
            None,
            vec![10, 9, 8, 7, 6],
            vec![5, 4, 3, 2, 1],
            false,
        ),
        ("", 0, 2.try_into().ok(), vec![10, 9], vec![8, 7], true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        // Each event's data is its own letter, so that its bytes can be found in the file.
        for letter in 'a'..='j' {
            let larger = if letter == 'j' { larger } else { 0 };
            // Less the quotes.
            let letters = letter.to_string().repeat(524_286 - metadata.len() + larger);
            let big = Emit {
                data: Some(format!("\"{letters}\"").into_bytes()),
                metadata: (!metadata.is_empty()).then(|| metadata.into()),
                ..named("blob.saved")
            };
            emit(&ledger, big).await.unwrap();
        }
        ledger.close().await;
        let path = dir.path().join("read.db");
        let list = |cursor: Option<&str>| {
            let conn = rusqlite::Connection::open(&path).unwrap();
            let page =
                ironflowx_events::list_events(&ReadStore(&conn), env.token(), limit, cursor, None);
            page.map(|p| {
                let sequences: Vec<u64> = p.events.iter().map(|e| e.sequence).collect();
                (sequences, p.next)
            })
        };
        let (listed, next) = list(None).unwrap();
        assert_eq!(listed, first);
        let after = list(next.as_deref()).unwrap();
        let third = third.then(|| format!("{}.{}", env.token(), second[second.len() - 1]));
        assert_eq!(after, (second.clone(), third));

        // Cut the chain of pages that holds the data of every event past the first page: SQLite
        // fails to read any of them now, and the first page lists all the same.
        let page_size: usize = rusqlite::Connection::open(&path)
            .and_then(|conn| conn.query_row("PRAGMA page_size", [], |r| r.get(0)))
            .unwrap();
        let mut file = std::fs::read(&path).unwrap();
        let past_letters: BTreeSet<u8> = (b'a'..).zip(1..=second[0]).map(|(l, _)| l).collect();
        let mut cut = BTreeSet::new();
        for page in file.chunks_mut(page_size) {
            let letter = page[4];
            let (next, data) = page.split_at_mut(4);
            if past_letters.contains(&letter) && data.iter().all(|&b| b == letter) {
                next.fill(0xff);
                cut.insert(letter);
            }
        }
        assert_eq!(cut, past_letters);
        std::fs::write(&path, file).unwrap();
        assert_eq!(list(None).unwrap(), (first, next.clone()));
        let err = list(next.as_deref()).unwrap_err();
        assert_eq!(
            store_message(err),
            "read store: database disk image is malformed"
        );
    }
}

#[test]
fn a_page_fails_when_the_read_store_cannot_read_an_event_on_it() {
    let token = new_env_ref().token();
    for (schema, failed) in [
        ("", "no such table: events"),
        // The size is readable and the event is not.
        (
            "CREATE TABLE events (sequence, data, metadata)",
            "no such column: id",
        ),
        (
            "CREATE VIEW events AS SELECT -1 AS sequence, 'x' AS id, 'x' AS name, x'' AS data,
             NULL AS metadata, 1 AS version, NULL AS idempotency_key, 0 AS time, '' AS emitted_by,
             NULL AS content_type",
            "Integer -1 out of range at index 0",
        ),
        // A content type this build does not know is not read as JSON.
        (
            "CREATE VIEW events AS SELECT 1 AS sequence, '019a8f3c-7e21-7b4a-9c3d-000000000001' AS id,
             'x' AS name, x'' AS data, NULL AS metadata, 1 AS version, NULL AS idempotency_key,
             0 AS time, 'embedder:x' AS emitted_by, 'text/html' AS content_type",
            "Conversion error from type Text at index: 9, invalid content type",
        ),
        // The size cannot be read: no integer, then an error from SQLite itself.
        (
            "CREATE VIEW events AS SELECT 1 AS sequence, 'x' AS id, 'x' AS name, NULL AS data,
             NULL AS metadata, 1 AS version, NULL AS idempotency_key, 0 AS time, '' AS emitted_by,
             NULL AS content_type",
            "Invalid column type Null at index: 1",
        ),
        (
            "CREATE VIEW events AS SELECT 1 AS sequence, 'x' AS id, 'x' AS name,
             abs(-9223372036854775808) AS data, NULL AS metadata, 1 AS version,
             NULL AS idempotency_key, 0 AS time, '' AS emitted_by,
             NULL AS content_type",
            "integer overflow",
        ),
    ] {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(schema).unwrap();
        let page = ironflowx_events::list_events(&ReadStore(&conn), token, None, None, None);
        let message = store_message(page.unwrap_err());
        // Less what rusqlite adds: the statement, or the column's name.
        let cause = message.split(" in SELECT").next().unwrap();
        let cause = cause.split(", name: ").next().unwrap();
        assert_eq!(cause, format!("read store: {failed}"));
    }
}

#[test]
fn a_page_looks_at_no_event_older_than_the_one_that_ends_it() {
    let token = new_env_ref().token();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    // Event 1 has no size.
    conn.execute_batch(
        "CREATE TABLE events (sequence INTEGER PRIMARY KEY, id, name, data, metadata, version,
                              idempotency_key, time, emitted_by, content_type);
         INSERT INTO events SELECT column1, '019a8f3c-7e21-7b4a-9c3d-00000000000' || column1,
             'x', column2, NULL, 1, NULL, 0, 'embedder:x', NULL
             FROM (VALUES (1, NULL), (2, x'31'), (3, x'31'));",
    )
    .unwrap();
    let list = |cursor: Option<&str>| {
        ironflowx_events::list_events(&ReadStore(&conn), token, 1.try_into().ok(), cursor, None)
    };
    let page = list(None).unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.next, Some(format!("{token}.3")));
    let err = list(page.next.as_deref()).unwrap_err();
    assert!(store_message(err).starts_with("read store: Invalid column type Null at index: 1,"));
}

#[tokio::test]
async fn a_second_open_is_locked_and_dropping_releases_it() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    let err = Ledger::open(dir.path(), env, clock()).await.err();
    assert!(matches!(err, Some(OpenError::Locked)), "{err:?}");
    drop(ledger);
    open(dir.path(), env).await;
}

#[tokio::test]
async fn a_failed_fold_ends_waiting_reads_and_reopen_applies_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    ledger.hold_fold();
    ledger.fail_next_fold();
    let id = emit(&ledger, named("a")).await.unwrap();
    {
        let read = get(&ledger, id);
        tokio::pin!(read);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut read)
                .await
                .is_err()
        );
        ledger.release_fold();
        assert_eq!(read.await.unwrap_err(), ReadError::Unavailable);
    }
    assert_eq!(
        emit(&ledger, named("b")).await.unwrap_err(),
        SubmitError::Unavailable
    );
    ledger.close().await;
    let ledger = open(dir.path(), env).await;
    assert_eq!(get(&ledger, id).await.unwrap().name, "a");
}

#[tokio::test]
async fn an_unknown_append_is_recovered_by_a_keyed_retry() {
    for landed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        ledger.fail_next_append(landed);
        let err = emit(&ledger, keyed("a", "k")).await.unwrap_err();
        assert_eq!(err, SubmitError::Unknown);
        let err = emit(&ledger, keyed("a", "k")).await.unwrap_err();
        assert_eq!(err, SubmitError::Unavailable);
        assert_eq!(all(&ledger).await.unwrap_err(), ReadError::Unavailable);
        ledger.close().await;

        let ledger = open(dir.path(), env).await;
        let before = all(&ledger).await.unwrap();
        assert_eq!(before.len(), usize::from(landed));
        let retry = outcome(&ledger, keyed("a", "k")).await.unwrap();
        let after = all(&ledger).await.unwrap();
        assert_eq!(after.len(), 1);
        let id = after[0].id;
        let expected = if landed {
            ItemOutcome::Duplicate(id)
        } else {
            ItemOutcome::New(id)
        };
        assert_eq!(retry, expected);
    }
}

#[tokio::test]
async fn a_refused_emit_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    let err = emit(&ledger, named("a..b")).await.unwrap_err();
    assert!(
        matches!(&err, SubmitError::Refused(r) if r.kind() == ErrorKind::Invalid),
        "{err:?}"
    );
    assert!(all(&ledger).await.unwrap().is_empty());
    // The next event still takes sequence 1: nothing was drawn.
    emit(&ledger, named("a")).await.unwrap();
    assert_eq!(names(&ledger).await, ["a"]);
}

#[test]
fn minted_tokens_are_distinct() {
    let tokens: BTreeSet<_> = (0..10_000)
        .map(|_| new_env_ref().token().to_string())
        .collect();
    assert_eq!(tokens.len(), 10_000);
}

/// One execution entry of each kind, about `run`, as a record holds them. Only execution rules
/// make a `RunCompleted` or a `RunFailed` entry, so those are read back from their bytes.
fn execution_entries(run: ironflowx_core::RunId) -> Vec<ironflowx_execution::Stored> {
    use ironflowx_execution::{Definition, Entry, Origin};
    let ended = |kind: u8, texts: &[&[u8]]| {
        let mut bytes = vec![kind];
        bytes.extend_from_slice(&36u32.to_le_bytes());
        bytes.extend_from_slice(run.to_string().as_bytes());
        for text in texts {
            bytes.extend_from_slice(&u32::try_from(text.len()).unwrap().to_le_bytes());
            bytes.extend_from_slice(text);
        }
        ironflowx_execution::decode(&mut bytes.as_slice()).expect("an entry")
    };
    let completed = ended(6, &[b"7"]);
    let failed = ended(10, &[b"ironflowx.executor_lost", "lost ✗".as_bytes()]);
    let entries = vec![
        Entry::FunctionPut(Definition {
            name: "charge".into(),
            code: "v1".into(),
            triggers: vec!["order.paid".into(), "订单.placed".into()],
            max_attempts: Some(5),
            first_delay_seconds: None,
            max_delay_seconds: Some(u32::MAX),
            run_timeout_seconds: None,
            step_timeout_seconds: None,
        }),
        Entry::RunCreated {
            run,
            sequence: u64::MAX,
            function: "charge".into(),
            code: "v1".into(),
            origin: Origin::Input(b"null".to_vec()),
        },
        Entry::RunCreated {
            run,
            sequence: 1,
            function: "notify".into(),
            code: "v2".into(),
            origin: Origin::Event("019a8f3c-7e21-7b4a-9c3d-5e6f7a8b9c0d".parse().unwrap()),
        },
        Entry::Claimed {
            run,
            execution: 3,
            lease_until: Timestamp::from_millis(-1),
        },
        Entry::LeaseRenewed {
            run,
            lease_until: Timestamp::from_millis(i64::MAX),
        },
        Entry::LeaseLost {
            run,
            lost_leases: 10,
        },
        Entry::Released { run },
        Entry::StepBegan {
            run,
            position: 1,
            name: "réserve".into(),
            once: true,
            input: Some(b"{}".to_vec()),
            execution: 3,
        },
        Entry::StepBegan {
            run,
            position: 2,
            name: "pay".into(),
            once: false,
            input: None,
            execution: 3,
        },
        Entry::StepCompleted {
            run,
            position: 1,
            output: b"{\"id\":  9007199254740993}".to_vec(),
        },
        Entry::StepFailed {
            run,
            position: 2,
            error: ironflowx_execution::RunError {
                code: Some("ironflowx.unknown_outcome".into()),
                message: "✗".into(),
                step: Some(ironflowx_execution::StepRef {
                    position: 2,
                    name: "pay".into(),
                }),
            },
        },
        Entry::StartKey {
            key: "ключ-1".into(),
            run,
        },
    ];
    // A failure that names its step: the position between the message and the name.
    let mut at_step = vec![13];
    for text in [run.to_string().as_bytes(), b"ironflowx.step_order", b"m"] {
        at_step.extend_from_slice(&u32::try_from(text.len()).unwrap().to_le_bytes());
        at_step.extend_from_slice(text);
    }
    at_step.extend_from_slice(&2u32.to_le_bytes());
    at_step.extend_from_slice(&3u32.to_le_bytes());
    at_step.extend_from_slice(b"pay");
    let at_step = ironflowx_execution::decode(&mut at_step.as_slice()).expect("an entry");
    let mut stored: Vec<_> = entries.into_iter().map(Into::into).collect();
    stored.extend([completed, failed, at_step]);
    stored
}

#[test]
fn records_round_trip() {
    let env = new_env_ref();
    let record = ironflowx_events::Record {
        time: Timestamp::from_millis(-5),
        events: vec![ironflowx_events::NewEvent {
            content_type: None,
            sequence: 7,
            id: "019a8f3c-7e21-7b4a-9c3d-5e6f7a8b9c0d".parse().unwrap(),
            name: "订单.placed".into(),
            data: b"{\"a\":1}".to_vec(),
            metadata: Some(b"{}".to_vec()),
            version: 3,
            idempotency_key: Some("k".into()),
        }],
    };
    let key: Emitter = "key:019a9f3e-7c2b-7d41-8a3e-5f6b7c8d9e0f".parse().unwrap();
    let id = uuid::Uuid::now_v7();
    for emitted_by in [emitter(), key] {
        assert_eq!(
            record::decode(&events(env.token(), id, &emitted_by, &record)),
            Some(record::Decoded::Entries {
                format: record::FORMAT,
                token: env.token(),
                id,
                emitted_by,
                entries: Entries {
                    record: record.clone(),
                    execution: Vec::new(),
                },
            })
        );
    }
    assert_eq!(
        record::decode(&record::genesis(env)),
        Some(record::Decoded::Genesis {
            format: record::FORMAT,
            env
        })
    );
    let mut trailing = record::genesis(env);
    trailing.push(0);
    assert_eq!(record::decode(&trailing), None);
    // Execution entries follow the events in their order.
    let run: ironflowx_core::RunId = "019a8f3c-7e21-7b4a-9c3d-5e6f7a8b9c0e".parse().unwrap();
    let execution = execution_entries(run);
    let entries = Entries {
        record: record.clone(),
        execution: execution.clone(),
    };
    let decoded = record::decode(&record::entries(env.token(), id, &emitter(), &entries));
    let Some(record::Decoded::Entries { entries: back, .. }) = decoded else {
        panic!("a record of entries decodes: {decoded:?}");
    };
    assert_eq!(back, entries);
    let empty = ironflowx_events::Record {
        events: vec![],
        ..record
    };
    let single = Entries {
        record: empty.clone(),
        execution: vec![
            ironflowx_execution::Entry::TerminalFailureReported { run, body: false }.into(),
        ],
    };
    let mut unknown = record::entries(env.token(), id, &emitter(), &single);
    let kind = events(env.token(), id, &emitter(), &empty).len();
    assert_eq!(unknown[kind], 18);
    let Some(record::Decoded::Entries { entries: back, .. }) = record::decode(&unknown) else {
        panic!("a terminal report decodes");
    };
    assert_eq!(back, single);
    // A sleep's companion decodes only right after its step's begin (D169).
    let began = ironflowx_execution::Entry::StepBegan {
        run,
        position: 2,
        name: "nap".into(),
        once: false,
        input: None,
        execution: 1,
    };
    let sleep = |position| ironflowx_execution::Entry::SleepScheduled {
        run,
        position,
        due_at: Timestamp::from_millis(60_000),
    };
    let other: ironflowx_core::RunId = "019a8f3c-7e21-7b4a-9c3d-5e6f7a8b9c0f".parse().unwrap();
    let elsewhere = ironflowx_execution::Entry::StepBegan {
        run: other,
        position: 2,
        name: "nap".into(),
        once: false,
        input: None,
        execution: 1,
    };
    let released = ironflowx_execution::Entry::Released { run };
    for (pair, decodes) in [
        (vec![began.clone(), sleep(2)], true),
        (vec![sleep(2)], false),
        (vec![began.clone(), sleep(3)], false),
        (vec![elsewhere, sleep(2)], false),
        (vec![began.clone(), released, sleep(2)], false),
    ] {
        let entries = Entries {
            record: empty.clone(),
            execution: pair.into_iter().map(Into::into).collect(),
        };
        let bytes = record::entries(env.token(), id, &emitter(), &entries);
        assert_eq!(record::decode(&bytes).is_some(), decodes, "{entries:?}");
    }
    // Nor with an event between them, of either kind: the encoder writes events first, so the
    // event is moved between the pair by hand.
    let pair: Vec<ironflowx_execution::Stored> = vec![began.into(), sleep(2).into()];
    let (mut b1, mut b2) = (Vec::new(), Vec::new());
    ironflowx_execution::encode(&pair[0], &mut b1);
    ironflowx_execution::encode(&pair[1], &mut b2);
    for content_type in [None, Some(ContentType::EventStream)] {
        let event = ironflowx_events::NewEvent {
            content_type,
            ..record.events[0].clone()
        };
        let with = |events: Vec<ironflowx_events::NewEvent>| {
            let entries = Entries {
                record: ironflowx_events::Record {
                    events,
                    ..record.clone()
                },
                execution: pair.clone(),
            };
            record::entries(env.token(), id, &emitter(), &entries)
        };
        let first = with(vec![event]);
        let head = with(vec![]).len() - b1.len() - b2.len();
        let event_bytes = &first[head..first.len() - b1.len() - b2.len()];
        assert!(record::decode(&first).is_some(), "the event first decodes");
        let between = [&first[..head], &b1, event_bytes, &b2].concat();
        assert_eq!(record::decode(&between), None, "{content_type:?} between");
    }
    // Change only the tag of the valid entry. Kind 20 is the next unassigned kind.
    for byte in [20, 0xFF] {
        unknown[kind] = byte;
        assert_eq!(record::decode(&unknown), None, "kind {byte}");
    }
    // A record ID that is not a UUIDv7 in its canonical text form, put in place of a good one.
    let good = events(env.token(), id, &emitter(), &empty);
    let at = good
        .windows(36)
        .position(|w| w == id.to_string().as_bytes());
    let at = at.unwrap();
    for bad in [
        "00000000-0000-0000-0000-000000000000",
        "019a8f3c-7e21-4b4a-9c3d-5e6f7a8b9c0d",
        "019a8f3c-7e21-7b4a-cc3d-5e6f7a8b9c0d",
        "019A8F3C-7E21-7B4A-9C3D-5E6F7A8B9C0D",
    ] {
        let mut bytes = good.clone();
        bytes[at..at + 36].copy_from_slice(bad.as_bytes());
        assert_eq!(record::decode(&bytes), None, "{bad}");
    }
    // The other text forms of the same ID, each with its own length prefix.
    let forms = [
        id.simple().to_string(),
        id.braced().to_string(),
        id.urn().to_string(),
    ];
    for form in forms {
        let mut bytes = good[..at - 4].to_vec();
        bytes.extend_from_slice(&u32::try_from(form.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(form.as_bytes());
        bytes.extend_from_slice(&good[at + 36..]);
        assert_eq!(record::decode(&bytes), None, "{form}");
    }
}

fn append(log: &SegmentLog, expected: ExpectedRevision, payload: Vec<u8>) {
    log.append(Submit {
        records: vec![NewRecord {
            stream: b"events".to_vec(),
            expected,
            key: None,
            payload,
        }],
    })
    .unwrap()
    .wait()
    .unwrap();
}

/// A ledger at `dir` holding events "a" and "b", closed; the ID of "a".
async fn two_events(dir: &Path, env: EnvRef) -> EventId {
    let ledger = open(dir, env).await;
    let id = emit(&ledger, keyed("a", "ka")).await.unwrap();
    emit(&ledger, keyed("b", "kb")).await.unwrap();
    ledger.close().await;
    id
}

/// What a test does to `read.db`, and why.
type Damage = (&'static str, fn(&Path));

/// The Open table's rebuild rows: each damage to `read.db` alone is rebuilt from the log.
#[tokio::test]
async fn a_read_store_that_cannot_be_trusted_is_rebuilt() {
    let damages: [Damage; 3] = [
        ("missing", |db| std::fs::remove_file(db).unwrap()),
        ("without meta", |db| {
            let conn = rusqlite::Connection::open(db).unwrap();
            conn.execute_batch("DROP TABLE meta").unwrap();
        }),
        ("unreadable", |db| {
            std::fs::write(db, b"not a database").unwrap()
        }),
    ];
    for (why, damage) in damages {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let id = two_events(dir.path(), env).await;
        damage(&dir.path().join("read.db"));
        let ledger = open(dir.path(), env).await;
        assert_eq!(names(&ledger).await, ["b", "a"], "{why}");
        let retry = outcome(&ledger, keyed("x", "ka")).await.unwrap();
        assert_eq!(retry, ItemOutcome::Duplicate(id), "{why}");
        // Sequences continue after the rebuilt rows.
        emit(&ledger, named("c")).await.unwrap();
        assert_eq!(names(&ledger).await, ["c", "b", "a"], "{why}");
    }
}

/// The read store proves the log lost durable records: refused, not rebuilt over. So is one a
/// writer from before the relabel made, which this one would otherwise rebuild (D153).
#[tokio::test]
async fn a_log_behind_its_read_store_is_refused() {
    for older in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        two_events(dir.path(), env).await;
        let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
        conn.execute_batch("UPDATE meta SET applied = 999").unwrap();
        if older {
            conn.execute_batch("ALTER TABLE event_idempotency RENAME TO idempotency")
                .unwrap();
        }
        drop(conn);
        let err = Ledger::open(dir.path(), env, clock()).await.err();
        assert!(
            matches!(err, Some(OpenError::Corrupt)),
            "older {older}: {err:?}"
        );
    }
}

/// A bad byte in an acknowledged record of the unsealed newest segment, after a clean close: a
/// later record, or the close frame the close wrote, proves the record was acknowledged. The log
/// itself refuses, so open answers `Corrupt` without the read store, changes no file, and keeps
/// refusing.
#[tokio::test]
async fn damage_to_an_acknowledged_record_is_refused_without_its_read_store() {
    for (why, last) in [
        ("the first record, later records after it", false),
        ("the last record, only the close frame after it", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        two_events(dir.path(), env).await;
        std::fs::remove_file(dir.path().join("read.db")).unwrap();
        let path = segment(dir.path());
        let mut bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            bytes[bytes.len() - 24],
            7,
            "{why}: the segment ends with a close frame"
        );
        let at = if last {
            bytes.len() - CLOSE_FRAME - 1
        } else {
            64 + 40
        };
        bytes[at] ^= 0xff;
        std::fs::write(&path, &bytes).unwrap();
        let files = listing(dir.path());
        for _ in 0..2 {
            let err = Ledger::open(dir.path(), env, clock()).await.err();
            assert!(matches!(err, Some(OpenError::Corrupt)), "{why}: {err:?}");
            // The log itself refuses, not only the ledger (segment-log ADRs 0068 and 0071).
            let err = SegmentLog::open(dir.path().join("log"), Options::default()).err();
            assert!(
                matches!(err, Some(segment_log_core::OpenError::Corrupt { .. })),
                "{why}: {err:?}"
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{why}");
        assert_eq!(listing(dir.path()), files, "{why}");
    }
}

/// A clean close writes a close frame of this many bytes after its last record (segment-log
/// format version 4).
const CLOSE_FRAME: usize = 32;

/// A crash writes no close frame, so a bad last record has nothing after it: the log cannot tell
/// it from a torn write and truncates it. Only `read.db` remembers it was acknowledged: with it,
/// open refuses; without it, open recovers the records before it and the last one is lost
/// unreported.
#[tokio::test]
async fn after_a_crash_a_bad_last_record_is_truncated_and_only_the_read_store_notices() {
    let damages: [Damage; 2] = [
        ("a flipped byte in the last frame", |path| {
            let mut bytes = std::fs::read(path).unwrap();
            *bytes.last_mut().unwrap() ^= 0xff;
            std::fs::write(path, bytes).unwrap();
        }),
        ("a torn write: the last frame cut short", |path| {
            cut(path, 5)
        }),
    ];
    for (why, damage) in damages {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        two_events(dir.path(), env).await;
        let path = segment(dir.path());
        // What a crash leaves: the same bytes, without the close frame.
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            bytes[bytes.len() - 24],
            7,
            "{why}: the segment ends with a close frame"
        );
        cut(&path, CLOSE_FRAME as u64);
        damage(&path);
        let err = Ledger::open(dir.path(), env, clock()).await.err();
        assert!(matches!(err, Some(OpenError::Corrupt)), "{why}: {err:?}");
        std::fs::remove_file(dir.path().join("read.db")).unwrap();
        let ledger = open(dir.path(), env).await;
        assert_eq!(names(&ledger).await, ["a"], "{why}");
    }
}

/// Cuts the last `n` bytes off the file at `path`.
fn cut(path: &Path, n: u64) {
    let len = std::fs::metadata(path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(len - n)
        .unwrap();
}

/// Every path under `dir`, relative to it.
fn listing(dir: &Path) -> BTreeSet<std::path::PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            out.insert(path.strip_prefix(dir).unwrap().to_path_buf());
        }
    }
    out
}

fn segment(dir: &Path) -> std::path::PathBuf {
    dir.join("log").join(format!("{:020}.seg", 0))
}

#[tokio::test]
async fn a_corrupt_log_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    two_events(dir.path(), env).await;
    // Covers a sealed segment; `damage_to_an_acknowledged_record_is_refused_without_its_read_store`
    // covers an unsealed one.
    SegmentLog::open(dir.path().join("log"), Options::default())
        .unwrap()
        .seal()
        .unwrap();
    // One byte inside the first record's frame, with later frames intact behind it.
    let path = segment(dir.path());
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[64 + 40] ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
    let err = Ledger::open(dir.path(), env, clock()).await.err();
    assert!(matches!(err, Some(OpenError::Corrupt)), "{err:?}");
}

#[tokio::test]
async fn a_log_in_an_unsupported_format_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    two_events(dir.path(), env).await;
    // The segment header's format version (bytes 4..6), under a valid header checksum.
    let path = segment(dir.path());
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[4..6].copy_from_slice(&999u16.to_le_bytes());
    let crc = crc32c(&bytes[..60]);
    bytes[60..64].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    let err = Ledger::open(dir.path(), env, clock()).await.err();
    assert!(matches!(err, Some(OpenError::Format)), "{err:?}");
}

/// CRC-32C (Castagnoli), bitwise: the segment header's checksum.
fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0x82f6_3b78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// D19: a sealed log opens and reads; the first emit is a fault.
#[tokio::test]
async fn a_sealed_log_opens_and_reads_and_refuses_the_first_emit() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    two_events(dir.path(), env).await;
    SegmentLog::open(dir.path().join("log"), Options::default())
        .unwrap()
        .seal()
        .unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(names(&ledger).await, ["b", "a"]);
    assert!(matches!(
        Ledger::open(dir.path(), env, clock()).await,
        Err(OpenError::Locked)
    ));
    let err = emit(&ledger, named("c")).await.unwrap_err();
    assert_eq!(err, SubmitError::Unavailable);
    assert_eq!(all(&ledger).await.unwrap_err(), ReadError::Unavailable);
}

/// A submission still queued when the ledger is dropped was never decided: it is not stored.
#[tokio::test]
async fn a_submission_queued_at_drop_is_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    ledger.hold_fold();
    emit(&ledger, named("a")).await.unwrap();
    {
        // Queued behind the held fold; its caller gives up waiting.
        let queued = emit(&ledger, named("queued"));
        tokio::pin!(queued);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut queued)
                .await
                .is_err()
        );
    }
    drop(ledger);
    let ledger = open(dir.path(), env).await;
    assert_eq!(names(&ledger).await, ["a"]);
}

/// Close, unlike drop, finishes every queued submission.
#[tokio::test]
async fn close_finishes_queued_submissions() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    ledger.hold_fold();
    emit(&ledger, named("a")).await.unwrap();
    // The submission enters the queue in its first poll and cannot complete while fold is held.
    abandon(emit(&ledger, named("queued"))).await;
    assert_eq!(ledger.close_with_state().await, LedgerState::Open);
    let ledger = open(dir.path(), env).await;
    assert_eq!(names(&ledger).await, ["queued", "a"]);
}

#[tokio::test]
async fn a_divergent_read_store_of_the_same_incarnation_is_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    for (path, name) in [(dir.path(), "mine"), (other.path(), "theirs")] {
        let ledger = open(path, env).await;
        emit(&ledger, keyed(name, "key")).await.unwrap();
        ledger.close().await;
    }
    std::fs::copy(other.path().join("read.db"), dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(names(&ledger).await, ["mine"]);
}

/// Every record of the closed ledger at `dir`, decoded, and its log's watermark.
fn log_records(dir: &Path) -> (Vec<record::Decoded>, u64) {
    let log = SegmentLog::open(dir.join("log"), Options::default()).unwrap();
    let records = log.read(0, usize::MAX).unwrap();
    let decoded = records.iter().map(|r| record::decode(&r.payload).unwrap());
    (decoded.collect(), log.watermark())
}

/// The IDs of the records after the genesis record, in log order.
fn record_ids(dir: &Path) -> Vec<uuid::Uuid> {
    let (records, _) = log_records(dir);
    let id = |r| match r {
        record::Decoded::Entries { id, .. } => Some(id),
        record::Decoded::Genesis { .. } => None,
    };
    records.into_iter().filter_map(id).collect()
}

/// Copies every file under `from` into the empty directory `to`.
fn copy_dir(from: &Path, to: &Path) {
    for path in listing(from) {
        if from.join(&path).is_dir() {
            std::fs::create_dir_all(to.join(&path)).unwrap();
        } else {
            std::fs::create_dir_all(to.join(&path).parent().unwrap()).unwrap();
            std::fs::copy(from.join(&path), to.join(&path)).unwrap();
        }
    }
}

/// Appends a record that holds no event to the closed ledger at `dir`, at time `T`.
fn append_eventless(dir: &Path, env: EnvRef) {
    let log = SegmentLog::open(dir.join("log"), Options::default()).unwrap();
    let revision = log.stream_head(b"events").unwrap().revision;
    let record = ironflowx_events::Record {
        time: Timestamp::from_millis(T),
        events: vec![],
    };
    let payload = events(env.token(), uuid::Uuid::now_v7(), &emitter(), &record);
    append(&log, ExpectedRevision::At(revision), payload);
}

#[tokio::test]
async fn a_fresh_ledger_writes_format_3() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    emit(&ledger, named("a")).await.unwrap();
    ledger.close().await;
    let format = |r: &record::Decoded| match *r {
        record::Decoded::Genesis { format, .. } | record::Decoded::Entries { format, .. } => format,
    };
    let (records, _) = log_records(dir.path());
    assert_eq!(records.iter().map(format).collect::<Vec<_>>(), [3, 3]);
}

/// The writer draws each record's ID at the append: a copy keeps the IDs it copied, and every
/// record each copy appends next has its own (D117). That the writer draws only UUIDv7s is
/// pinned by the decoder, which refuses any other ID at the reopen.
#[tokio::test]
async fn records_appended_to_two_copies_of_a_directory_have_their_own_ids() {
    let dir = tempfile::tempdir().unwrap();
    let copy = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    emit(&ledger, named("a")).await.unwrap();
    ledger.close().await;
    copy_dir(dir.path(), copy.path());
    for path in [dir.path(), copy.path()] {
        let ledger = open(path, env).await;
        emit(&ledger, named("b")).await.unwrap();
        emit(&ledger, named("c")).await.unwrap();
        ledger.close().await;
    }
    let (mine, theirs) = (record_ids(dir.path()), record_ids(copy.path()));
    assert_eq!((mine.len(), theirs.len()), (3, 3));
    assert_eq!(mine[0], theirs[0], "the copied record keeps its ID");
    let all: BTreeSet<_> = mine.iter().chain(&theirs[1..]).collect();
    assert_eq!(all.len(), 5, "{mine:?} {theirs:?}");
}

/// Open compares the last applied record's ID with the log's record at that position (D117,
/// LED-8 and LED-12 extended): a read store of a copy that diverged after its last event, by a
/// record of the same kind at the same position and time, holding no event, is rebuilt. The
/// open appends nothing, and the rebuilt store reopens as it is.
#[tokio::test]
async fn a_read_store_of_a_copy_diverged_by_a_record_without_events_is_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    emit(&ledger, named("a")).await.unwrap();
    ledger.close().await;
    copy_dir(dir.path(), other.path());
    for path in [dir.path(), other.path()] {
        append_eventless(path, env);
        open(path, env).await.close().await;
    }
    std::fs::copy(other.path().join("read.db"), dir.path().join("read.db")).unwrap();
    let ours = record_ids(dir.path());
    assert_ne!(ours[1], record_ids(other.path())[1]);
    let (_, watermark) = log_records(dir.path());
    let db = dir.path().join("read.db");
    for open_ in ["rebuilds", "reopens"] {
        let ledger = open(dir.path(), env).await;
        assert_eq!(names(&ledger).await, ["a"], "{open_}");
        let last = crate::store::last_record(&ledger.store.lock().unwrap()).unwrap();
        assert_eq!(last, Some(ours[1].to_string()), "{open_}");
        ledger.close().await;
        assert_eq!(
            log_records(dir.path()).1,
            watermark,
            "{open_}: open appended"
        );
        // A rebuild would drop a table the fold knows nothing of: the reopen keeps it.
        let conn = rusqlite::Connection::open(&db).unwrap();
        let sentinel = "SELECT count(*) FROM sqlite_master WHERE name = 'sentinel'";
        let kept: u64 = conn.query_row(sentinel, [], |r| r.get(0)).unwrap();
        assert_eq!(kept, u64::from(open_ == "reopens"), "{open_}");
        conn.execute_batch("CREATE TABLE IF NOT EXISTS sentinel (x)")
            .unwrap();
    }
}

/// A read store whose record ID matches the log's record at its applied position is kept, a
/// matching store being one the writer's own fold left; one without an ID there is rebuilt (D117).
#[tokio::test]
async fn a_read_store_is_kept_only_when_its_record_id_matches() {
    for (damage, kept) in [
        ("", true),
        ("UPDATE meta SET record_id = NULL", false),
        // The right ID in another text form: the fold stores only the canonical one.
        ("UPDATE meta SET record_id = upper(record_id)", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        emit(&ledger, named("a")).await.unwrap();
        ledger.close().await;
        let db = dir.path().join("read.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        // A row the log does not hold: a rebuild would put "a" back.
        conn.execute_batch(&format!("UPDATE events SET name = 'kept'; {damage}"))
            .unwrap();
        drop(conn);
        // The log's end is past the applied position: open compares at the position.
        append_eventless(dir.path(), env);
        let ledger = open(dir.path(), env).await;
        let expected = if kept { "kept" } else { "a" };
        assert_eq!(names(&ledger).await, [expected], "{damage}");
        ledger.close().await;
        let conn = rusqlite::Connection::open(&db).unwrap();
        let sql = "SELECT applied, record_id FROM meta";
        let meta: (u64, Option<String>) = conn
            .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        let id = record_ids(dir.path())[1].to_string();
        assert_eq!(meta, (3, Some(id)), "{damage}");
    }
}

/// A read store that holds only the genesis record has no record ID; one that says otherwise is
/// rebuilt (D117).
#[tokio::test]
async fn a_read_store_of_only_the_genesis_record_has_no_record_id() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    open(dir.path(), env).await.close().await;
    let db = dir.path().join("read.db");
    let meta = || {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let sql = "SELECT applied, record_id FROM meta";
        let row = conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)));
        row.unwrap()
    };
    assert_eq!(meta(), (1u64, None::<String>));
    for id in [uuid::Uuid::now_v7().to_string(), "not a record ID".into()] {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("UPDATE meta SET record_id = ?1", [&id])
            .unwrap();
        drop(conn);
        open(dir.path(), env).await.close().await;
        assert_eq!(meta(), (1, None), "{id}");
    }
}

#[tokio::test]
async fn a_missing_log_preserves_a_populated_foreign_store() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    two_events(dir.path(), env).await;
    std::fs::rename(dir.path().join("log"), dir.path().join("backup")).unwrap();
    assert!(matches!(
        Ledger::open(dir.path(), new_env_ref(), clock()).await,
        Err(OpenError::Corrupt)
    ));
    let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    assert_eq!(crate::store::applied(&conn).unwrap(), 3);
}

#[tokio::test]
async fn abandoned_waiters_do_not_fill_an_unbounded_writer_queue() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    ledger.hold_fold();
    emit(&ledger, named("first")).await.unwrap();
    // Poll each submit once and cancel before releasing the writer.
    for _ in 0..17 {
        tokio::select! {
            biased;
            result = emit(&ledger, named("queued")) => panic!("unexpected reply {result:?}"),
            () = std::future::ready(()) => {}
        }
    }
    ledger.close().await;
    let ledger = open(dir.path(), env).await;
    assert_eq!(all(&ledger).await.unwrap().len(), 17); // first plus 16 admitted
}

#[tokio::test]
async fn a_writer_panic_before_append_refuses_queued_work() {
    /// Its first reading, the open's (RUN-18), is `T`; the next waits for the test, then panics.
    struct Panics(std::sync::mpsc::Receiver<()>, std::sync::atomic::AtomicBool);
    impl ironflowx_core::Clock for Panics {
        fn now(&self) -> Timestamp {
            if !self.1.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Timestamp::from_millis(T);
            }
            self.0.recv().unwrap();
            panic!("clock failed");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    let ledger = Ledger::open(
        dir.path(),
        new_env_ref(),
        Panics(wait, std::sync::atomic::AtomicBool::new(false)),
    )
    .await
    .unwrap();
    let first = emit(&ledger, named("first"));
    let second = emit(&ledger, named("queued"));
    tokio::pin!(first, second);
    tokio::select! {
        biased;
        r = &mut first => panic!("{r:?}"),
        r = &mut second => panic!("{r:?}"),
        () = std::future::ready(()) => {}
    }
    release.send(()).unwrap();
    assert_eq!(first.await.unwrap_err(), SubmitError::Unavailable);
    assert_eq!(ledger.state(), LedgerState::Unavailable);
    assert_eq!(second.await.unwrap_err(), SubmitError::Unavailable);
}

#[tokio::test]
async fn an_empty_log_preserves_a_store_with_unreadable_progress() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("read.db");
    std::fs::write(&db, b"damaged database").unwrap();
    let result = Ledger::open(dir.path(), new_env_ref(), clock()).await;
    assert!(matches!(result, Err(OpenError::Io(_))));
    assert_eq!(std::fs::read(db).unwrap(), b"damaged database");
}

#[tokio::test]
async fn every_event_records_who_emitted_it_across_reopen_and_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    let batch = Submission::Events(Events::Batch(["a", "b", "c"].map(named).into()));
    let app = SubmitAs::embedder("billing app").unwrap();
    let committed = ledger.submit(batch, app.clone()).await.unwrap();
    let solo = emit(&ledger, named("d")).await.unwrap();
    let expected = [
        emitter(),
        Emitter::from(app.clone()),
        Emitter::from(app.clone()),
        Emitter::from(app),
    ];
    let emitters = async |ledger: &Ledger| -> Vec<Emitter> {
        all(ledger)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.emitted_by)
            .collect()
    };
    assert_eq!(emitters(&ledger).await, expected);
    let ItemOutcome::New(first) = items(committed.outcome)[0] else {
        panic!("a new event");
    };
    let read = get(&ledger, first).await.unwrap();
    assert_eq!(read.emitted_by.to_string(), "embedder:billing app");
    assert_eq!(get(&ledger, solo).await.unwrap().emitted_by, emitter());
    ledger.close().await;
    let ledger = open(dir.path(), env).await;
    assert_eq!(emitters(&ledger).await, expected);
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(emitters(&ledger).await, expected);
}

/// A directory from 0.1 (format 1) or 0.2–0.3 (format 2) is refused, not misread (D8).
#[tokio::test]
async fn an_older_format_directory_is_refused_as_another_format() {
    for format in [1u16, 2] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        {
            let log = SegmentLog::open(dir.path().join("log"), Options::default()).unwrap();
            let mut genesis = record::genesis(env);
            genesis[1..3].copy_from_slice(&format.to_le_bytes());
            append(&log, ExpectedRevision::Empty, genesis);
        }
        let err = Ledger::open(dir.path(), env, clock()).await.err();
        assert!(
            matches!(err, Some(OpenError::Format)),
            "format {format}: {err:?}"
        );
        assert_eq!(
            err.unwrap().to_string(),
            "the ledger directory is in another format",
            "format {format}"
        );
    }
}

/// Every file under `dir` with its bytes, and every directory.
fn contents(dir: &Path) -> Vec<(std::path::PathBuf, Option<Vec<u8>>)> {
    let read = |p: &Path| p.is_file().then(|| std::fs::read(p).unwrap());
    let whole = |p: std::path::PathBuf| (p.clone(), read(&dir.join(&p)));
    listing(dir).into_iter().map(whole).collect()
}

/// Opening an existing ledger refuses a directory that holds none, whatever else it holds, and
/// creates nothing in it: the records are lost, and a fresh ledger would hide that (TEN-12).
#[tokio::test]
async fn opening_an_existing_ledger_refuses_a_missing_one_and_changes_nothing() {
    type Loss = (&'static str, fn(&Path));
    let losses: [Loss; 7] = [
        ("the directory", |d| std::fs::remove_dir_all(d).unwrap()),
        ("its contents", |d| {
            std::fs::remove_dir_all(d).unwrap();
            std::fs::create_dir(d).unwrap();
        }),
        ("the log, the read store kept", |d| {
            std::fs::remove_dir_all(d.join("log")).unwrap();
        }),
        ("the log's contents", |d| {
            std::fs::remove_dir_all(d.join("log")).unwrap();
            std::fs::create_dir(d.join("log")).unwrap();
        }),
        ("the log's segments", |d| {
            std::fs::remove_file(segment(d)).unwrap();
        }),
        ("the log's segments, files the log ignores left", |d| {
            std::fs::remove_file(segment(d)).unwrap();
            let names = [
                "notes.seg",
                "0.seg",
                "0000000000000000000a.seg",
                "00000000000000000000.bak",
            ];
            for name in names {
                std::fs::write(d.join("log").join(name), "").unwrap();
            }
        }),
        ("every record, the genesis record too", |d| {
            std::fs::remove_dir_all(d.join("log")).unwrap();
            drop(SegmentLog::open(d.join("log"), Options::default()).unwrap());
        }),
    ];
    for (lost, lose) in losses {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("ledger");
        let env = new_env_ref();
        two_events(&dir, env).await;
        lose(&dir);
        let before = contents(root.path());
        let err = Ledger::open_existing_blocking(&dir, env, clock()).err();
        assert!(matches!(err, Some(OpenError::Missing)), "{lost}: {err:?}");
        assert_eq!(contents(root.path()), before, "{lost}");
    }
}

/// An existing ledger opens with its records, and is refused as `open` refuses it.
#[tokio::test]
async fn opening_an_existing_ledger_opens_or_refuses_it_as_open_does() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    two_events(dir.path(), env).await;
    let ledger = Ledger::open_existing_blocking(dir.path(), env, clock()).unwrap();
    assert_eq!(names(&ledger).await, ["b", "a"]);
    let err = Ledger::open_existing_blocking(dir.path(), env, clock()).err();
    assert!(matches!(err, Some(OpenError::Locked)), "{err:?}");
    ledger.close().await;
    let before = contents(dir.path());
    let err = Ledger::open_existing_blocking(dir.path(), new_env_ref(), clock()).err();
    assert!(matches!(err, Some(OpenError::WrongIncarnation)), "{err:?}");
    assert_eq!(contents(dir.path()), before, "another incarnation");
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = Ledger::open_existing_blocking(dir.path(), env, clock()).unwrap();
    assert_eq!(names(&ledger).await, ["b", "a"]);
}

/// Whether `f` is ready when polled once.
fn ready<F: Future>(f: std::pin::Pin<&mut F>) -> bool {
    f.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        .is_ready()
}

/// Starts `call`, then gives up waiting for it.
async fn abandon<T: std::fmt::Debug>(call: impl Future<Output = T>) {
    tokio::select! {
        biased;
        r = call => panic!("answered {r:?}"),
        () = std::future::ready(()) => {}
    }
}

/// Reads `T` each time the test sends `false`; panics when it sends `true`.
struct Stepped(std::sync::mpsc::Receiver<bool>);

impl ironflowx_core::Clock for Stepped {
    fn now(&self) -> Timestamp {
        assert!(!self.0.recv().unwrap(), "the clock panics");
        Timestamp::from_millis(T)
    }
}

/// A way a ledger fails: its failing call, held until the test has arranged the failure.
struct Way {
    name: &'static str,
    /// The failing call is a read, whose query is held; else an emit, whose decision is.
    reads: bool,
    /// The query, or the clock the decision reads, panics.
    panics: bool,
    /// The log is sealed before the ledger opens.
    sealed: bool,
    /// Run on `read.db`.
    sql: &'static str,
    arrange: fn(&Ledger),
}

const WAY: Way = Way {
    name: "",
    reads: false,
    panics: false,
    sealed: false,
    sql: "",
    arrange: |_| {},
};

const WAYS: [Way; 9] = [
    Way {
        name: "append lost",
        arrange: |l| l.fail_next_append(false),
        ..WAY
    },
    Way {
        name: "append landed",
        arrange: |l| l.fail_next_append(true),
        ..WAY
    },
    Way {
        name: "sealed log",
        sealed: true,
        ..WAY
    },
    Way {
        name: "fold",
        arrange: Ledger::fail_next_fold,
        ..WAY
    },
    Way {
        name: "fold in the read store",
        sql: "CREATE TRIGGER t BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'x'); END",
        ..WAY
    },
    Way {
        name: "emit in the read store",
        sql: "DROP TABLE events",
        ..WAY
    },
    Way {
        name: "read in the read store",
        reads: true,
        sql: "DROP TABLE events",
        ..WAY
    },
    Way {
        name: "panicking query",
        reads: true,
        panics: true,
        ..WAY
    },
    Way {
        name: "writer panic",
        panics: true,
        ..WAY
    },
];

/// Each way a ledger fails, the failing call started and then abandoned, so nobody waits for an
/// answer when it happens: the fault is signalled all the same, and stays.
#[tokio::test]
async fn each_failure_is_signalled_with_no_call_in_flight() {
    for way in WAYS {
        let name = way.name;
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        open(dir.path(), env).await.close().await;
        if way.sealed {
            SegmentLog::open(dir.path().join("log"), Options::default())
                .unwrap()
                .seal()
                .unwrap();
        }
        let (step, steps) = std::sync::mpsc::channel();
        // The open reads the clock once, for its open time (RUN-18).
        step.send(false).unwrap();
        let ledger = Ledger::open(dir.path(), env, Stepped(steps)).await.unwrap();
        let mut faulted = std::pin::pin!(ledger.faulted());
        assert!(!ready(faulted.as_mut()), "{name}: open");
        assert_eq!(ledger.state(), LedgerState::Open, "{name}");

        let (go, gone) = std::sync::mpsc::channel::<()>();
        if way.reads {
            let read = ledger.read(move |v| {
                gone.recv().unwrap();
                assert!(!way.panics, "a query bug");
                ironflowx_events::list_events(v, env.token(), None, None, None)
            });
            abandon(read).await;
        } else {
            abandon(emit(&ledger, named("a"))).await;
        }
        let db = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
        db.execute_batch(way.sql).unwrap();
        (way.arrange)(&ledger);
        assert!(!ready(faulted.as_mut()), "{name}: not yet");
        if way.reads {
            go.send(()).unwrap();
        } else {
            step.send(way.panics).unwrap();
        }

        let signalled = tokio::time::timeout(Duration::from_secs(10), faulted).await;
        assert!(signalled.is_ok(), "{name}: not signalled");
        assert_eq!(ledger.state(), LedgerState::Unavailable, "{name}");
        // At once, also to a task that has spent its budget.
        while tokio::task::coop::has_budget_remaining() {
            tokio::task::consume_budget().await;
        }
        let later = std::pin::pin!(ledger.faulted());
        assert!(ready(later), "{name}: taken after the fault");
        // Not settled by what failed: a later call is refused too.
        let refused = emit(&ledger, named("b")).await.unwrap_err();
        assert_eq!(refused, SubmitError::Unavailable, "{name}");
        ledger.close().await;
    }
}

/// A ledger that answers is not faulted, whatever it refuses, and neither its close nor its drop is
/// a fault: what `faulted` gave before stays pending.
#[tokio::test]
async fn neither_a_refusal_nor_a_close_is_a_fault() {
    for close in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let ledger = open(dir.path(), new_env_ref()).await;
        let mut faulted = std::pin::pin!(ledger.faulted());
        emit(&ledger, keyed("a", "k")).await.unwrap();
        emit(&ledger, keyed("a", "k")).await.unwrap();
        let refused = emit(&ledger, named("a..b")).await;
        let Err(SubmitError::Refused(r)) = refused else {
            panic!("{refused:?}");
        };
        let name = (ErrorKind::Invalid, "event name has an empty segment");
        assert_eq!((r.kind(), r.message()), name);
        let token = ledger.env().token();
        let refused = ledger
            .read(move |v| ironflowx_events::list_events(v, token, None, Some("bad"), None))
            .await;
        let Err(ReadError::Refused(r)) = refused else {
            panic!("{refused:?}");
        };
        let cursor = (ErrorKind::Invalid, "invalid cursor");
        assert_eq!((r.kind(), r.message()), cursor);
        assert!(!ready(faulted.as_mut()));
        assert_eq!(ledger.state(), LedgerState::Open);
        // Queued behind the held fold: a close commits it, a drop refuses it.
        ledger.hold_fold();
        emit(&ledger, named("b")).await.unwrap();
        abandon(emit(&ledger, named("queued"))).await;
        let mut unpolled = std::pin::pin!(ledger.faulted());
        if close {
            ledger.close().await;
        } else {
            drop(ledger);
        }
        assert!(!ready(faulted.as_mut()), "close: {close}");
        assert!(!ready(unpolled.as_mut()), "close: {close}");
    }
}

/// A fault while a close or a drop finishes the fold is one, and outlasts the ledger.
#[tokio::test]
async fn a_fault_during_a_close_or_drop_is_signalled() {
    for close in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let ledger = open(dir.path(), new_env_ref()).await;
        ledger.hold_fold();
        ledger.fail_next_fold();
        emit(&ledger, named("a")).await.unwrap();
        let mut faulted = std::pin::pin!(ledger.faulted());
        assert!(!ready(faulted.as_mut()));
        if close {
            assert_eq!(ledger.close_with_state().await, LedgerState::Open);
        } else {
            drop(ledger);
        }
        assert!(ready(faulted), "close: {close}");
    }
}

#[tokio::test]
async fn close_reports_a_fault_published_after_the_hosts_last_observation() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    ledger.hold_fold();
    ledger.fail_next_fold();
    emit(&ledger, named("a")).await.unwrap();
    let mut faulted = std::pin::pin!(ledger.faulted());
    assert!(!ready(faulted.as_mut()));
    ledger.release_fold();
    tokio::time::timeout(Duration::from_secs(10), faulted)
        .await
        .unwrap();
    assert_eq!(ledger.close_with_state().await, LedgerState::Unavailable);
}

/// Panics when it is dropped, as the writer ends.
struct PanicsOnDrop;

impl ironflowx_core::Clock for PanicsOnDrop {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(T)
    }
}

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        panic!("the clock's drop panics");
    }
}

#[tokio::test]
async fn a_panic_as_the_writer_ends_is_signalled() {
    for close in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path(), new_env_ref(), PanicsOnDrop).await;
        let ledger = ledger.unwrap();
        let mut faulted = std::pin::pin!(ledger.faulted());
        assert!(!ready(faulted.as_mut()));
        if close {
            ledger.close().await;
        } else {
            drop(ledger);
        }
        assert!(ready(faulted), "close: {close}");
    }
}

/// An explanation abandoned before it reads the clock does not carry the clock past the writer:
/// the read waits on the read store's lock, held here, holding its handle across the close, and
/// the clock still drops as the writer ends, so its panic is signalled.
#[tokio::test]
async fn an_abandoned_explanation_leaves_the_clock_to_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open(dir.path(), new_env_ref(), PanicsOnDrop).await;
    let ledger = ledger.unwrap();
    let mut faulted = std::pin::pin!(ledger.faulted());
    let store = ledger.store.clone();
    let (locked, holding) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _held = store.lock().unwrap();
        locked.send(()).unwrap();
        released.recv().unwrap();
    });
    holding.recv().unwrap();
    {
        let mut explain = std::pin::pin!(ledger.explain("0190b5f0-0000-7000-8000-000000000999"));
        assert!(!ready(explain.as_mut()));
    }
    ledger.close().await;
    assert!(ready(faulted.as_mut()), "the clock dropped after the close");
    release.send(()).unwrap();
    holder.join().unwrap();
}

/// Poisons the read store's lock without failing the ledger, as another thread may find it between
/// a query's panic and the fault: whoever finds it fails the ledger.
#[tokio::test]
async fn whoever_finds_the_read_store_poisoned_fails_the_ledger() {
    for finder in ["read", "decide", "fold"] {
        let dir = tempfile::tempdir().unwrap();
        let ledger = open(dir.path(), new_env_ref()).await;
        let faulted = ledger.faulted();
        ledger.hold_fold();
        if finder == "fold" {
            emit(&ledger, named("a")).await.unwrap();
        }
        let store = ledger.store.clone();
        let poison = std::thread::spawn(move || {
            let _held = store.lock().unwrap();
            panic!("a query bug");
        });
        poison.join().unwrap_err();
        assert_eq!(ledger.state(), LedgerState::Open, "{finder}");
        match finder {
            "read" => assert_eq!(all(&ledger).await.unwrap_err(), ReadError::Unavailable),
            "decide" => {
                let refused = emit(&ledger, named("a")).await.unwrap_err();
                assert_eq!(refused, SubmitError::Unavailable);
            }
            _ => ledger.release_fold(),
        }
        let signalled = tokio::time::timeout(Duration::from_secs(10), faulted).await;
        assert!(signalled.is_ok(), "{finder}: not signalled");
        ledger.close().await;
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

/// A query its caller abandoned can end after the ledger closed, which is no fault.
#[test]
fn a_query_that_fails_after_close_is_no_fault() {
    for panics in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (go, gone) = std::sync::mpsc::channel::<()>();
        let (start, started) = std::sync::mpsc::channel::<()>();
        let rt = runtime();
        let ledger = rt.block_on(open(dir.path(), new_env_ref()));
        let mut faulted = std::pin::pin!(ledger.faulted());
        let token = ledger.env().token();
        rt.block_on(async {
            let read = ledger.read(move |v| {
                start.send(()).unwrap();
                gone.recv().unwrap();
                assert!(!panics, "a query bug");
                ironflowx_events::list_events(v, token, None, None, None)
            });
            abandon(read).await;
            started.recv().unwrap();
            let db = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
            db.execute_batch("DROP TABLE events").unwrap();
            ledger.close().await;
        });
        go.send(()).unwrap();
        // Waits for the query to end.
        drop(rt);
        assert!(!ready(faulted.as_mut()), "panics: {panics}");
    }
}

/// A read whose query never ran, its runtime shut down, answers as a failed ledger, so it fails it.
#[test]
fn a_read_on_a_runtime_that_shut_down_fails_the_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime();
    let ledger = rt.block_on(open(dir.path(), new_env_ref()));
    let handle = rt.handle().clone();
    drop(rt);
    let read = handle.block_on(all(&ledger));
    assert_eq!(read.unwrap_err(), ReadError::Unavailable);
    assert_eq!(ledger.state(), LedgerState::Unavailable);
}

/// A close first polled on a runtime that has shut down drops the ledger, which joins the writer:
/// only a join finds the panic of its end.
#[test]
fn a_close_on_a_runtime_that_shut_down_joins_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime();
    let ledger = rt.block_on(Ledger::open(dir.path(), new_env_ref(), PanicsOnDrop));
    let ledger = ledger.unwrap();
    let faulted = std::pin::pin!(ledger.faulted());
    let handle = rt.handle().clone();
    drop(rt);
    let close = std::panic::AssertUnwindSafe(|| handle.block_on(ledger.close()));
    std::panic::catch_unwind(close).unwrap_err();
    assert!(ready(faulted));
}

/// Its drop, as the writer ends, ends the receiver's wait.
struct Telling(std::sync::mpsc::Sender<()>);

impl ironflowx_core::Clock for Telling {
    fn now(&self) -> Timestamp {
        let _ = self.0.send(());
        Timestamp::from_millis(T)
    }
}

/// A close ends the queue before its blocking work has a thread: the only one here is busy until
/// the writer has ended.
#[test]
fn a_close_ends_the_queue_without_a_blocking_thread() {
    let dir = tempfile::tempdir().unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_time()
        .build()
        .unwrap();
    let closed = rt.block_on(async {
        let ledger = Ledger::open(dir.path(), new_env_ref(), Telling(tell)).await;
        tokio::task::spawn_blocking(move || while told.recv().is_ok() {});
        tokio::time::timeout(Duration::from_secs(10), ledger.unwrap().close()).await
    });
    rt.shutdown_background();
    closed.expect("the close ended the queue");
}

#[tokio::test]
async fn the_ledger_gets_an_event_and_lists_pages_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    let a = emit(&ledger, named("a")).await.unwrap();
    emit(&ledger, named("b")).await.unwrap();
    let got = ledger.get_event(&a.to_string()).await.unwrap();
    assert_eq!((got.id, &*got.name), (a, "a"));
    let Err(ReadError::Refused(r)) = ledger.get_event("evt_unknown").await else {
        panic!("an unknown ID was found");
    };
    assert_eq!(
        (r.kind(), r.message()),
        (ErrorKind::NotFound, "event not found")
    );
    let first = ledger
        .list_events(1.try_into().ok(), None, None)
        .await
        .unwrap();
    assert_eq!(
        first.events.iter().map(|e| &*e.name).collect::<Vec<_>>(),
        ["b"]
    );
    let rest = ledger
        .list_events(None, first.next.as_deref(), None)
        .await
        .unwrap();
    assert_eq!(
        rest.events.iter().map(|e| &*e.name).collect::<Vec<_>>(),
        ["a"]
    );
    assert_eq!(rest.next, None);
}

/// A store written before an index existed gains it at open, with no rebuild, which a sentinel
/// table left in the store shows: an event name's index, and a code label's two (D139).
#[tokio::test]
async fn reopening_an_existing_read_store_adds_the_later_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    let event = emit(&ledger, named("a")).await.unwrap();
    ledger.close().await;

    let db = dir.path().join("read.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "DROP INDEX events_by_name; DROP INDEX runs_by_code; DROP INDEX runs_by_code_status;
             CREATE TABLE sentinel (x);",
        )
        .unwrap();
    }

    let ledger = open(dir.path(), env).await;
    let page = ledger.list_events(None, None, Some("a")).await.unwrap();
    assert_eq!(
        page.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        [event]
    );
    assert_eq!(page.next, None);
    ledger.close().await;

    let conn = rusqlite::Connection::open(&db).unwrap();
    let sentinel = "SELECT count(*) FROM sqlite_master WHERE name = 'sentinel'";
    let kept: u64 = conn.query_row(sentinel, [], |r| r.get(0)).unwrap();
    assert_eq!(kept, 1, "the store was rebuilt");
    for (index, expected) in [
        ("events_by_name", &["name", "sequence"][..]),
        ("runs_by_code", &["code", "sequence"]),
        ("runs_by_code_status", &["code", "status", "sequence"]),
    ] {
        let sql = format!("SELECT name FROM pragma_index_info('{index}') ORDER BY seqno");
        let mut cols = conn.prepare(&sql).unwrap();
        let cols = cols
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(cols, expected, "{index}");
    }
}

#[tokio::test]
async fn a_cursor_from_another_incarnation_is_refused() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let other = open(one.path(), new_env_ref()).await;
    emit(&other, named("a")).await.unwrap();
    emit(&other, named("b")).await.unwrap();
    let cursor = other
        .list_events(1.try_into().ok(), None, None)
        .await
        .unwrap()
        .next;
    let ledger = open(two.path(), new_env_ref()).await;
    emit(&ledger, named("a")).await.unwrap();
    let Err(ReadError::Refused(r)) = ledger.list_events(None, cursor.as_deref(), None).await else {
        panic!("another incarnation's cursor was accepted");
    };
    assert_eq!(
        (r.kind(), r.message()),
        (ErrorKind::Invalid, "invalid cursor")
    );
}

#[tokio::test]
async fn the_ledger_errors_are_rust_errors_that_say_what_failed() {
    // D84: `Display` carries the inner text, so no error has a `source()`.
    fn shown(e: &impl std::error::Error) -> String {
        assert!(e.source().is_none(), "{e} has a source()");
        e.to_string()
    }
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    let Err(SubmitError::Refused(r)) = emit(&ledger, named("a..b")).await else {
        panic!("a bad name was accepted");
    };
    assert_eq!(shown(&r), "event name has an empty segment");
    assert_eq!(
        shown(&SubmitError::Refused(r.clone())),
        "event name has an empty segment"
    );
    assert_eq!(
        shown(&ReadError::Refused(r)),
        "event name has an empty segment"
    );
    assert_eq!(
        shown(&SubmitError::Unknown),
        "the submission's outcome is unknown, and the ledger is unavailable until it is reopened"
    );
    assert_eq!(
        shown(&SubmitError::Unavailable),
        "the ledger is unavailable until it is reopened"
    );
    assert_eq!(
        shown(&ReadError::Unavailable),
        "the ledger is unavailable until it is reopened"
    );
}

/// Submits an execution command as the tests' embedder: execution rules' outcome.
async fn execute(
    ledger: &Ledger,
    cmd: ironflowx_execution::Command,
) -> Result<ironflowx_execution::Outcome, SubmitError> {
    match ledger
        .submit(Submission::Execution(cmd), embedder())
        .await?
        .outcome
    {
        Outcome::Execution(o) => Ok(o),
        Outcome::Events(items) => panic!("a command answered {items:?}"),
    }
}

/// RUN-2: a run's completion and its end event are one record, the event sequenced after every
/// stored event; RUN-11: a read store rebuilt from the log answers the same.
#[tokio::test]
async fn a_runs_end_and_its_event_are_one_record() {
    use ironflowx_execution::{Command, Definition, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    emit(&ledger, named("before")).await.unwrap();
    let put = Command::PutFunction(Definition {
        name: "charge".into(),
        code: "v1".into(),
        triggers: vec![],
        max_attempts: None,
        first_delay_seconds: None,
        max_delay_seconds: None,
        run_timeout_seconds: None,
        step_timeout_seconds: None,
    });
    execute(&ledger, put).await.unwrap();
    let start = start("charge");
    let Answer::RunStarted { run, .. } = execute(&ledger, start).await.unwrap() else {
        panic!("a run");
    };
    let claim = ironflowx_execution::Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: None,
        wait_seconds: None,
    };
    let Answer::Claimed(Some(claim)) = execute(&ledger, claim).await.unwrap() else {
        panic!("a claim");
    };
    let complete = Command::Complete {
        lease: claim.lease.to_string(),
        steps: 0,
        output: Some(b"[1]".to_vec()),
    };
    let ended = execute(&ledger, complete.clone()).await.unwrap();
    assert!(matches!(ended, Answer::RunEnded(_)));
    // Sent again: answered, and nothing appended.
    let (_, watermark) = {
        ledger.close().await;
        log_records(dir.path())
    };
    let ledger = open(dir.path(), env).await;
    assert_eq!(execute(&ledger, complete).await.unwrap(), ended);
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    ledger.close().await;
    let (records, after) = log_records(dir.path());
    assert_eq!(after, watermark, "a repeated completion appends nothing");
    let Some(record::Decoded::Entries { entries, .. }) = records.last() else {
        panic!("a record of entries");
    };
    // The one execution entry is the run's completion with its output: kind 6, the run's ID, `[1]`.
    let [completion] = entries.execution.as_slice() else {
        panic!("one execution entry: {entries:?}");
    };
    let mut written = Vec::new();
    ironflowx_execution::encode(completion, &mut written);
    let mut expected = vec![6, 36, 0, 0, 0];
    expected.extend_from_slice(run.to_string().as_bytes());
    expected.extend_from_slice(&[3, 0, 0, 0]);
    expected.extend_from_slice(b"[1]");
    assert_eq!(written, expected);
    let [event] = entries.record.events.as_slice() else {
        panic!("one event: {entries:?}");
    };
    assert_eq!(
        (event.name.as_str(), event.sequence),
        ("ironflowx.run.completed", 2)
    );
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(ledger.get_run(&run.to_string()).await.unwrap(), read);
    assert_eq!(names(&ledger).await, ["ironflowx.run.completed", "before"]);
    ledger.close().await;
}

/// RUN-2 and RUN-11 for a failure: the tenth lost lease fails the run in the claim's record, with
/// `ironflowx.run.failed`, and a rebuilt read store reads the run back the same.
#[tokio::test]
async fn a_runs_failure_and_its_event_are_one_record() {
    use ironflowx_execution::{Command, Entry, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    let claim = || Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    for execution in 1..=10 {
        let Answer::Claimed(Some(c)) = execute(&ledger, claim()).await.unwrap() else {
            panic!("claim {execution} takes the run");
        };
        assert_eq!(c.lease.execution, execution);
        clock.step(10_000);
    }
    assert_eq!(
        execute(&ledger, claim()).await.unwrap(),
        Answer::Claimed(None)
    );
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    let error = read.error.clone().expect("an error");
    assert_eq!(
        (
            read.status,
            read.execution,
            read.lost_leases,
            error.code.as_deref().unwrap()
        ),
        (
            ironflowx_execution::Status::Failed,
            10,
            10,
            "ironflowx.executor_lost"
        )
    );
    ledger.close().await;
    let (records, _) = log_records(dir.path());
    let Some(record::Decoded::Entries { entries, .. }) = records.last() else {
        panic!("a record of entries");
    };
    let [lost, failed] = entries.execution.as_slice() else {
        panic!("a loss and a failure: {entries:?}");
    };
    assert_eq!(
        *lost,
        Entry::LeaseLost {
            run,
            lost_leases: 10
        }
    );
    let mut written = Vec::new();
    ironflowx_execution::encode(failed, &mut written);
    assert_eq!(written[0], 10, "a run's failure: {failed:?}");
    let [event] = entries.record.events.as_slice() else {
        panic!("one event: {entries:?}");
    };
    let data = format!(
        r#"{{"run_id":"{run}","function":"charge","code":"v1","error":{{"code":"ironflowx.executor_lost","message":"{}"}}}}"#,
        error.message
    );
    assert_eq!(
        (event.name.as_str(), event.data.as_slice()),
        ("ironflowx.run.failed", data.as_bytes())
    );
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(ledger.get_run(&run.to_string()).await.unwrap(), read);
    ledger.close().await;
}

/// A step's output sets a run's lost leases back to 0 at the read store, and a rebuilt one reads
/// the same (RUN-9, RUN-11).
#[tokio::test]
async fn a_steps_output_sets_the_lost_leases_back_to_0() {
    use ironflowx_execution::{Command, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    let claim = |seconds| Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(seconds),
        wait_seconds: None,
    };
    execute(&ledger, claim(10)).await.unwrap();
    clock.step(10_000);
    let Answer::Claimed(Some(c)) = execute(&ledger, claim(20)).await.unwrap() else {
        panic!("the lapsed lease is taken");
    };
    let id = run.to_string();
    assert_eq!(ledger.get_run(&id).await.unwrap().lost_leases, 1);
    let lease = c.lease.to_string();
    // A second on, so the begin's renewal is not the claim's own deadline.
    clock.step(1_000);
    let begin = Command::BeginStep {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin).await.unwrap();
    let begun = ledger.get_run(&id).await.unwrap();
    assert_eq!(begun.lost_leases, 1, "a begin is no progress");
    // The begin renewed the second claim's lease by its own length, as the store holds it.
    let renewed = Timestamp::from_millis(T + 10_000 + 1_000 + 20_000);
    assert_eq!(begun.lease_until, Some(renewed));
    let complete = Command::CompleteStep {
        lease,
        position: 1,
        output: None,
    };
    execute(&ledger, complete).await.unwrap();
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!((read.lost_leases, read.execution), (0, 2));
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(ledger.get_run(&run.to_string()).await.unwrap(), read);
    ledger.close().await;
}

/// The claim's query reads through its indexes, three branches per pair, whatever the ended runs
/// and however many runs are due: SQLite's plan for it scans no table, for one pair and for two.
/// The queued branch, and the running branch of deadlines at least the longest lease past the
/// open, read their index in order with no sort, so their limit stops them; the running branch of
/// deadlines before that reads its index up to its bound, so it sorts only those lapsed leases, by
/// when each may be taken (Opening); then the few rows the branches return are sorted to merge
/// them.
#[test]
fn the_claim_query_scans_no_table() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open_blocking(dir.path(), new_env_ref(), clock()).unwrap();
    let conn = ledger.store.lock().unwrap();
    for pairs in [1, 2] {
        let sql = crate::store::claim_sql(pairs);
        let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let mut values: Vec<rusqlite::types::Value> =
            vec![T.into(), 0.into(), 1.into(), T.into(), (T + 900_000).into()];
        values.extend((0..pairs * 2).map(|i| format!("p{i}").into()));
        let steps: Vec<String> = plan
            .query_map(rusqlite::params_from_iter(values), |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let steps = steps.join("; ");
        assert!(!steps.contains("SCAN runs"), "{steps}");
        let index = |index, bound| {
            format!("USING INDEX {index} (function=? AND code=? AND status=? AND {bound})")
        };
        let due = index("runs_due", "due_at<?");
        let late = index("runs_lapse", "lease_until>? AND lease_until<?");
        let near = index("runs_lapse", "lease_until<?");
        assert_eq!(steps.matches("SEARCH runs").count(), 3 * pairs, "{steps}");
        for unsorted in [&due, &late] {
            let unsorted = format!("{unsorted}; SCAN (subquery");
            assert_eq!(steps.matches(&unsorted).count(), pairs, "{steps}");
        }
        let sorted = format!("{near}; USE TEMP B-TREE FOR ORDER BY; SCAN (subquery");
        assert_eq!(steps.matches(&sorted).count(), pairs, "{steps}");
    }
    drop(conn);
    drop(ledger);
}

/// A recorded step asked about again is answered its output and appends nothing; so is its
/// completion sent again.
#[tokio::test]
async fn a_replayed_step_appends_nothing() {
    use ironflowx_execution::{Begun, Command, Definition, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    let put = Command::PutFunction(Definition {
        name: "charge".into(),
        code: "v1".into(),
        triggers: vec![],
        max_attempts: None,
        first_delay_seconds: None,
        max_delay_seconds: None,
        run_timeout_seconds: None,
        step_timeout_seconds: None,
    });
    execute(&ledger, put).await.unwrap();
    let start = start("charge");
    execute(&ledger, start).await.unwrap();
    let claim = ironflowx_execution::Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: None,
        wait_seconds: None,
    };
    let Answer::Claimed(Some(claim)) = execute(&ledger, claim).await.unwrap() else {
        panic!("a claim");
    };
    let lease = claim.lease.to_string();
    let begin = Command::BeginStep {
        lease: lease.clone(),
        position: 1,
        name: "reserve".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    let output = br#"{"id":  9007199254740993}"#.to_vec();
    let complete = Command::CompleteStep {
        lease,
        position: 1,
        output: Some(output.clone()),
    };
    execute(&ledger, begin.clone()).await.unwrap();
    execute(&ledger, complete.clone()).await.unwrap();
    ledger.close().await;
    let (_, before) = log_records(dir.path());
    let ledger = open(dir.path(), env).await;
    let replayed = execute(&ledger, begin).await.unwrap();
    assert_eq!(
        replayed,
        Answer::StepBegun(Begun::Completed {
            output: output.clone()
        })
    );
    assert_eq!(
        execute(&ledger, complete).await.unwrap(),
        Answer::StepCompleted { output }
    );
    ledger.close().await;
    assert_eq!(log_records(dir.path()).1, before);
}

fn put(name: &str, code: &str, triggers: &[&str]) -> ironflowx_execution::Command {
    ironflowx_execution::Command::PutFunction(ironflowx_execution::Definition {
        name: name.into(),
        code: code.into(),
        triggers: triggers.iter().map(|t| (*t).to_owned()).collect(),
        max_attempts: None,
        first_delay_seconds: None,
        max_delay_seconds: None,
        run_timeout_seconds: None,
        step_timeout_seconds: None,
    })
}

fn start(function: &str) -> ironflowx_execution::Command {
    start_with(function, None, None)
}

fn start_with(
    function: &str,
    input: Option<&[u8]>,
    key: Option<&str>,
) -> ironflowx_execution::Command {
    ironflowx_execution::Command::StartRun {
        function: function.into(),
        input: input.map(<[u8]>::to_vec),
        idempotency_key: key.map(str::to_owned),
    }
}

/// A claim of `pairs`: the run it took, if any.
async fn claim_of(ledger: &Ledger, pairs: &[&str]) -> Option<ironflowx_core::RunId> {
    let cmd = ironflowx_execution::Command::Claim {
        functions: pairs.iter().map(|p| (*p).to_owned()).collect(),
        lease_seconds: None,
        wait_seconds: None,
    };
    match execute(ledger, cmd).await.unwrap() {
        ironflowx_execution::Outcome::Claimed(claim) => claim.map(|c| c.lease.run),
        other => panic!("a claim answered {other:?}"),
    }
}

async fn started(ledger: &Ledger, function: &str) -> ironflowx_core::RunId {
    match execute(ledger, start(function)).await.unwrap() {
        ironflowx_execution::Outcome::RunStarted { run, .. } => run,
        other => panic!("a start answered {other:?}"),
    }
}

/// RUN-7 on the read store: a claim takes a run only of a pair it names, name and label together,
/// and of the runs it may take, the first created when they are due alike.
#[tokio::test]
async fn a_claim_takes_a_run_of_a_pair_it_names_whole() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    execute(&ledger, put("refund", "v2", &[])).await.unwrap();
    // Created against name order, so neither the names nor the pairs give creation order.
    let refund = started(&ledger, "refund").await;
    let charge = started(&ledger, "charge").await;
    // Each name with the other's label: neither run is of such a pair.
    assert_eq!(claim_of(&ledger, &["charge@v2", "refund@v1"]).await, None);
    // Both due at the same time: creation order.
    let both = ["charge@v1", "refund@v2"];
    assert_eq!(claim_of(&ledger, &both).await, Some(refund));
    assert_eq!(claim_of(&ledger, &both).await, Some(charge));
    assert_eq!(claim_of(&ledger, &both).await, None);
    ledger.close().await;
}

/// A relabel's mark and fields read as stored, or fail the read: a damaged one never reads as a
/// default, a run that was not relabelled or a journal entry with an empty label, nor a flag but 0
/// or 1 as set.
#[tokio::test]
async fn a_damaged_relabel_column_fails_its_read() {
    use ironflowx_execution::{Command, ExecutionView};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, Some(run));
    let relabel = Command::Relabel {
        run: run.to_string(),
        code: "v2".into(),
        if_unheld: false,
    };
    execute(&ledger, relabel).await.unwrap();
    // So the relabel is not the last record, which a writer checks at open.
    emit(&ledger, named("after")).await.unwrap();
    ledger.close().await;
    // Every format-3 writer from before the relabel probes `idempotency` at open, which this store
    // lacks: it rebuilds from the log and stops at the relabel, rather than reuse runs whose mark
    // it ignores. It reads `meta` first, so a log shorter than the store is still `Corrupt` to it.
    let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    let probe = conn.prepare("SELECT key, event_id FROM idempotency LIMIT 0");
    assert!(probe.is_err());
    let meta: (u64, String, String, u16) = conn
        .query_row("SELECT applied, env_id, token, format FROM meta", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap();
    let expected = (
        log_records(dir.path()).1,
        env.id().to_string(),
        env.token().to_string(),
        crate::record::FORMAT,
    );
    assert_eq!(meta, expected);
    let reads = |damage: &str| {
        let db = tempfile::NamedTempFile::new().unwrap();
        std::fs::copy(dir.path().join("read.db"), db.path()).unwrap();
        let conn = rusqlite::Connection::open(db.path()).unwrap();
        conn.execute_batch(damage).unwrap();
        let view = ReadStore(&conn);
        (
            view.run(run).is_ok(),
            view.journal_rows(
                run,
                None,
                0,
                &mut ironflowx_execution::PageBudget::new(std::num::NonZeroU32::new(200)),
            )
            .is_ok(),
        )
    };
    assert_eq!(reads(""), (true, true), "the undamaged store reads");
    for (damage, read) in [
        ("UPDATE runs SET relabelled = X'FF'", (false, true)),
        (
            "UPDATE journal SET from_code = NULL WHERE kind = 'relabelled'",
            (true, false),
        ),
        (
            "UPDATE journal SET from_code = X'FF' WHERE kind = 'relabelled'",
            (true, false),
        ),
        (
            "UPDATE journal SET code = X'FF' WHERE kind = 'relabelled'",
            (true, false),
        ),
        (
            "UPDATE journal SET ended = X'FF' WHERE kind = 'relabelled'",
            (true, false),
        ),
        ("UPDATE runs SET relabelled = 2", (false, true)),
        ("UPDATE runs SET relabelled = -1", (false, true)),
        (
            "UPDATE journal SET ended = 2 WHERE kind = 'relabelled'",
            (true, false),
        ),
        (
            "UPDATE journal SET ended = -1 WHERE kind = 'relabelled'",
            (true, false),
        ),
    ] {
        assert_eq!(reads(damage), read, "{damage}");
    }
}

/// OPR-13 on the ledger: a relabel sent with `if_unheld` and a claim of the run's pair, sent at
/// once, are decided one after the other by the writer, so exactly one of them takes the run: the
/// relabel moves it before the claim looks, or the claim holds it and the relabel is refused.
#[tokio::test]
async fn a_relabel_if_unheld_racing_a_claim_never_ends_its_execution() {
    use ironflowx_execution::{Command, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let claim = || Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: None,
        wait_seconds: Some(0),
    };
    let relabel_of = |run: ironflowx_core::RunId| Command::Relabel {
        run: run.to_string(),
        code: "v2".into(),
        if_unheld: true,
    };
    // Each order alone: a relabel first moves the run where the claim does not look; a claim
    // first holds it, and the relabel is refused.
    let first = started(&ledger, "charge").await;
    let moved = execute(&ledger, relabel_of(first)).await.unwrap();
    assert!(
        matches!(moved, Answer::Relabelled { changed: true, .. }),
        "{moved:?}"
    );
    assert_eq!(
        execute(&ledger, claim()).await.unwrap(),
        Answer::Claimed(None)
    );
    let second = started(&ledger, "charge").await;
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, Some(second));
    let held = execute(&ledger, relabel_of(second)).await.unwrap_err();
    assert!(
        matches!(&held, SubmitError::Refused(r) if r.reason() == Some("run_held")),
        "{held:?}"
    );
    for _ in 0..50 {
        let run = started(&ledger, "charge").await;
        let relabel = Command::Relabel {
            run: run.to_string(),
            code: "v2".into(),
            if_unheld: true,
        };
        // No wait: a claim that finds nothing answers at once.
        let claim = Command::Claim {
            functions: vec!["charge@v1".into()],
            lease_seconds: None,
            wait_seconds: Some(0),
        };
        let (claimed, relabelled) =
            tokio::join!(execute(&ledger, claim), execute(&ledger, relabel));
        match (claimed.unwrap(), relabelled) {
            (Answer::Claimed(None), Ok(Answer::Relabelled { changed: true, .. })) => {}
            (Answer::Claimed(Some(c)), Err(SubmitError::Refused(r))) => {
                assert_eq!((c.lease.run, r.reason()), (run, Some("run_held")));
            }
            other => panic!("both or neither took the run: {other:?}"),
        }
    }
    ledger.close().await;
}

/// A put that changes a function replaces its triggers whole, on the read store and after a
/// rebuild.
#[tokio::test]
async fn a_changed_put_replaces_the_definition_whole() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &["b", "a"]))
        .await
        .unwrap();
    execute(&ledger, put("charge", "v2", &["a"])).await.unwrap();
    let f = ledger.get_function("charge").await.unwrap();
    assert_eq!(
        (f.definition.code.as_str(), f.definition.triggers.as_slice()),
        ("v2", ["a".to_owned()].as_slice())
    );
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(ledger.get_function("charge").await.unwrap(), f);
    ledger.close().await;
}

/// A step the run counts that the read store lost fails the ledger, as any store failure does;
/// a rebuilt read store has it again.
#[tokio::test]
async fn a_lost_step_fails_the_ledger() {
    use ironflowx_execution::Command;
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    claim_of(&ledger, &["charge@v1"]).await.unwrap();
    let begin = Command::BeginStep {
        lease: format!("{run}.1"),
        position: 1,
        name: "reserve".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin.clone()).await.unwrap();
    // A read waits for the fold of every acknowledged record, so the step is there to delete.
    assert_eq!(ledger.get_run(&run.to_string()).await.unwrap().steps, 1);
    let deleted = ledger
        .store
        .lock()
        .unwrap()
        .execute("DELETE FROM steps", [])
        .unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(
        execute(&ledger, begin.clone()).await,
        Err(SubmitError::Unavailable)
    );
    assert_eq!(ledger.state(), LedgerState::Unavailable);
    ledger.close().await;
    // Its rows deleted, its tables whole: open keeps it, and only a rebuild finds the step again.
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    let again = execute(&ledger, begin).await.unwrap();
    let run_again = ironflowx_execution::Begun::Run {
        attempt: 1,
        timeout_at: None,
    };
    assert_eq!(again, ironflowx_execution::Outcome::StepBegun(run_again));
    ledger.close().await;
}

/// A waiting claim's wake: `Changes` resolves once a commit is folded, once for it, and at a
/// failure; after a close it never does, as the close is no change.
#[tokio::test]
async fn changes_resolve_at_a_commit_and_a_failure_and_never_after_a_close() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    let mut changes = ledger.changes();
    assert!(!ready(std::pin::pin!(changes.changed())));
    let a = emit(&ledger, named("a")).await.unwrap();
    // Folded, by a read, so the hold below holds b's fold, not a's.
    get(&ledger, a).await.unwrap();
    assert!(ready(std::pin::pin!(changes.changed())), "a fold");
    assert!(
        !ready(std::pin::pin!(changes.changed())),
        "a fold tells once"
    );
    // Taken once b is committed, and before its fold fails: a commit is no change until folded.
    ledger.hold_fold();
    ledger.fail_next_fold();
    emit(&ledger, named("b")).await.unwrap();
    let mut at_fold = ledger.changes();
    assert!(!ready(std::pin::pin!(at_fold.changed())));
    assert!(
        !ready(std::pin::pin!(changes.changed())),
        "b committed, not folded"
    );
    ledger.release_fold();
    ledger.faulted().await;
    assert!(ready(std::pin::pin!(at_fold.changed())), "a failure");
    // A failed ledger's claim read is refused, as every read is.
    let claim = ironflowx_execution::Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: None,
        wait_seconds: None,
    };
    let read = ledger.claimable(&claim, &clock()).await;
    assert_eq!(read, Err(ReadError::Unavailable));
    ledger.close().await;

    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    let mut changes = ledger.changes();
    ledger.close().await;
    assert!(!ready(std::pin::pin!(changes.changed())), "a close");
}

fn listed(page: &crate::FunctionPage) -> Vec<&str> {
    page.functions
        .iter()
        .map(|f| f.definition.name.as_str())
        .collect()
}

/// Functions list by name from the read store, page by page; a cursor stays valid across a reopen
/// and a rebuilt read store, another incarnation's is refused, and a stored definition holds only
/// the policy fields that were put.
#[tokio::test]
async fn functions_list_by_name_across_reopen_and_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    let empty = ledger.list_functions(None, None).await.unwrap();
    assert_eq!((empty.functions.len(), empty.next), (0, None));
    for name in ["c", "a", "b"] {
        execute(&ledger, put(name, "v1", &[])).await.unwrap();
    }
    let attempts = ironflowx_execution::Command::PutFunction(ironflowx_execution::Definition {
        max_attempts: Some(3),
        ..definition("b")
    });
    execute(&ledger, attempts).await.unwrap();
    let first = ledger
        .list_functions(2.try_into().ok(), None)
        .await
        .unwrap();
    assert_eq!(listed(&first), ["a", "b"]);
    assert_eq!(first.next, Some(format!("{}.b", env.token())));
    let b = &first.functions[1].definition;
    assert_eq!(
        (b.max_attempts, b.first_delay_seconds, b.max_delay_seconds),
        (Some(3), None, None)
    );
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    let rest = ledger
        .list_functions(2.try_into().ok(), first.next.as_deref())
        .await
        .unwrap();
    assert_eq!((listed(&rest), rest.next.clone()), (vec!["c"], None));
    let all = ledger.list_functions(None, None).await.unwrap();
    assert_eq!(
        &all.functions[..2],
        first.functions.as_slice(),
        "rebuilt alike"
    );
    ledger.close().await;

    let other = tempfile::tempdir().unwrap();
    let ledger = open(other.path(), new_env_ref()).await;
    let Err(ReadError::Refused(r)) = ledger.list_functions(None, first.next.as_deref()).await
    else {
        panic!("another incarnation's cursor was accepted");
    };
    assert_eq!(
        (r.kind(), r.message()),
        (ErrorKind::Invalid, "invalid cursor")
    );
    ledger.close().await;
}

fn definition(name: &str) -> ironflowx_execution::Definition {
    let ironflowx_execution::Command::PutFunction(d) = put(name, "v1", &[]) else {
        unreachable!()
    };
    d
}

/// The cap per event name counts on the read store the functions triggered by that name, but the
/// one being put: a 21st is refused, one of the 20 is put again, and other names count apart.
#[tokio::test]
async fn the_read_store_counts_the_functions_an_event_name_triggers() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    for i in 0..20 {
        let name = format!("f{i:02}");
        execute(&ledger, put(&name, "v1", &["order.placed", "order.paid"]))
            .await
            .unwrap();
    }
    let Err(SubmitError::Refused(r)) = execute(&ledger, put("late", "v1", &["order.placed"])).await
    else {
        panic!("a 21st function of one event name was put");
    };
    assert_eq!(
        (r.kind(), r.hint()),
        (
            ErrorKind::ResourceExhausted,
            Some(
                "\"order.placed\" triggers 20 other functions already: put 1 of them without it first"
            )
        )
    );
    // Another name is not "order.placed"'s.
    execute(&ledger, put("late", "v1", &["order.shipped"]))
        .await
        .unwrap();
    let again = execute(&ledger, put("f07", "v2", &["order.placed", "order.paid"])).await;
    assert!(
        matches!(
            again,
            Ok(ironflowx_execution::Outcome::FunctionPut { changed: true, .. })
        ),
        "{again:?}"
    );
    ledger.close().await;
}

/// The cap per environment counts every function on the read store: with 999 there, a new one is
/// put, the next refused, and one of the 1,000 is still put again.
#[tokio::test]
async fn the_read_store_counts_the_functions_of_an_environment() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("seed", "v1", &[])).await.unwrap();
    ledger.close().await;
    // 998 more rows, written where `decide` reads them: 1,000 puts through an engine take tens of
    // seconds in a debug build (reviewers' runs); execution rules' test of the cap puts 1,000.
    let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 998)
         INSERT INTO functions SELECT 'f' || i, 'v1', NULL, NULL, NULL, 0, put_by, NULL, NULL
             FROM n, (SELECT put_by FROM functions WHERE name = 'seed');",
    )
    .unwrap();
    drop(conn);
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("new", "v1", &[])).await.unwrap();
    let Err(SubmitError::Refused(r)) = execute(&ledger, put("newer", "v1", &[])).await else {
        panic!("a 1,001st function was put");
    };
    assert_eq!(
        (r.kind(), r.message()),
        (
            ErrorKind::ResourceExhausted,
            "an environment holds at most 1000 functions"
        )
    );
    execute(&ledger, put("new", "v2", &[])).await.unwrap();
    ledger.close().await;
}

/// A stored function the read store cannot read fails the list, and the ledger, rather than drop
/// out of a page.
#[tokio::test]
async fn a_function_the_read_store_cannot_read_fails_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("a", "v1", &[])).await.unwrap();
    execute(&ledger, put("b", "v1", &[])).await.unwrap();
    ledger.close().await;
    let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    conn.execute(
        "UPDATE functions SET put_by = 'nobody' WHERE name = 'b'",
        [],
    )
    .unwrap();
    drop(conn);
    let ledger = open(dir.path(), env).await;
    assert_eq!(
        ledger.list_functions(None, None).await,
        Err(ReadError::Unavailable)
    );
    // The ledger has failed: a read of a readable function is refused too.
    assert_eq!(ledger.get_function("a").await, Err(ReadError::Unavailable));
    ledger.close().await;
}

/// A claim of `pairs`: what it took, whole.
async fn claim_whole(ledger: &Ledger, pairs: &[&str]) -> Option<ironflowx_execution::Claim> {
    let cmd = ironflowx_execution::Command::Claim {
        functions: pairs.iter().map(|p| (*p).to_owned()).collect(),
        lease_seconds: None,
        wait_seconds: None,
    };
    match execute(ledger, cmd).await.unwrap() {
        ironflowx_execution::Outcome::Claimed(claim) => claim,
        other => panic!("a claim answered {other:?}"),
    }
}

/// The record at the end of the log, its events and execution entries.
fn last_entries(dir: &Path) -> Entries {
    match log_records(dir).0.pop() {
        Some(record::Decoded::Entries { entries, .. }) => entries,
        other => panic!("a record of entries: {other:?}"),
    }
}

/// RUN-6: an event's runs commit in its record, one for each function its name triggers, in
/// function-name order, each naming the event (D101) and created by the emit's attribution
/// (TEN-6); a claim of one carries the event whole; a rebuilt read store answers the same.
#[tokio::test]
async fn an_events_runs_commit_in_its_record() {
    use ironflowx_execution::{Entry, Origin, Status};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    // SQLite returns rows in no promised order without ORDER BY: reversed, so only the query's own
    // clause gives name order.
    ledger
        .store
        .lock()
        .unwrap()
        .pragma_update(None, "reverse_unordered_selects", true)
        .unwrap();
    // Put against name order, and with a function of another event and one of none.
    execute(&ledger, put("notify", "v1", &["order.placed"]))
        .await
        .unwrap();
    execute(
        &ledger,
        put("charge", "v2", &["order.paid", "order.placed"]),
    )
    .await
    .unwrap();
    execute(&ledger, put("audit", "v1", &["order.paid"]))
        .await
        .unwrap();
    execute(&ledger, put("idle", "v1", &[])).await.unwrap();
    let sent = Emit {
        data: Some(br#"{"id":  12345678901234567890}"#.to_vec()),
        metadata: Some(br#"{"trace":"t-1"}"#.to_vec()),
        version: Some(3),
        ..keyed("order.placed", "k-1")
    };
    let id = emit(&ledger, sent).await.unwrap();
    let event = get(&ledger, id).await.unwrap();
    ledger.close().await;
    let entries = last_entries(dir.path());
    assert_eq!(entries.record.events.len(), 1);
    assert_eq!(entries.record.events[0].id, id);
    let [charge_created, notify_created] = entries.execution.as_slice() else {
        panic!("two runs: {entries:?}");
    };
    let ledger = open(dir.path(), env).await;
    let charge = claim_whole(&ledger, &["charge@v2"]).await.expect("a run");
    assert_eq!(charge.origin, Origin::Event(event.clone()));
    let notify = claim_whole(&ledger, &["notify@v1"]).await.expect("a run");
    assert_eq!(notify.origin, Origin::Event(event.clone()));
    for pair in ["charge@v2", "notify@v1", "audit@v1", "idle@v1"] {
        assert_eq!(claim_of(&ledger, &[pair]).await, None, "{pair}");
    }
    let expected = |run, sequence, function: &str, code: &str| Entry::RunCreated {
        run,
        sequence,
        function: function.into(),
        code: code.into(),
        origin: Origin::Event(id),
    };
    assert_eq!(
        *charge_created,
        expected(charge.lease.run, 1, "charge", "v2")
    );
    assert_eq!(
        *notify_created,
        expected(notify.lease.run, 2, "notify", "v1")
    );
    let read = ledger.get_run(&charge.lease.run.to_string()).await.unwrap();
    assert_eq!(
        (read.origin.clone(), read.created_by.clone(), read.status),
        (Origin::Event(id), emitter(), Status::Running)
    );
    assert_eq!(read.created_at, event.time);
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    let rebuilt = ledger.get_run(&charge.lease.run.to_string()).await.unwrap();
    assert_eq!(rebuilt, read);
    ledger.close().await;
}

/// RUN-6: an idempotent repeat creates no run and appends nothing; of a batch, each stored event
/// creates its run, in input order, and a refused item or a duplicate creates none.
#[tokio::test]
async fn only_an_emits_new_events_create_runs() {
    use ironflowx_execution::Origin;
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &["order.placed"]))
        .await
        .unwrap();
    let first = emit(&ledger, keyed("order.placed", "k-1")).await.unwrap();
    ledger.close().await;
    let (_, before) = log_records(dir.path());
    let ledger = open(dir.path(), env).await;
    let again = outcome(&ledger, keyed("order.placed", "k-1"))
        .await
        .unwrap();
    assert_eq!(again, ItemOutcome::Duplicate(first));
    let batch = vec![
        named("order.placed"),
        named("order..placed"),
        keyed("order.placed", "k-1"),
        named("order.placed"),
    ];
    let committed = ledger
        .submit(Submission::Events(Events::Batch(batch)), embedder())
        .await
        .unwrap();
    let items = items(committed.outcome);
    let (ItemOutcome::New(second), ItemOutcome::Refused(_), ItemOutcome::Duplicate(dup)) =
        (&items[0], &items[1], &items[2])
    else {
        panic!("{items:?}");
    };
    let ItemOutcome::New(third) = &items[3] else {
        panic!("{items:?}");
    };
    assert_eq!(*dup, first);
    let mut events = Vec::new();
    while let Some(claim) = claim_whole(&ledger, &["charge@v1"]).await {
        let Origin::Event(event) = claim.origin else {
            panic!("a triggered run carries its event");
        };
        events.push(event.id);
    }
    assert_eq!(events, [first, *second, *third]);
    ledger.close().await;
    let (records, _) = log_records(dir.path());
    // The repeat appended nothing: the batch's record follows the first emit's.
    let batch_record = usize::try_from(before).unwrap();
    let Some(record::Decoded::Entries { entries, .. }) = records.get(batch_record) else {
        panic!("the batch's record");
    };
    assert_eq!(entries.record.events.len(), 2);
    assert_eq!(entries.execution.len(), 2);
}

/// RUN-14, D104: an engine event creates no run, even when the read store holds a trigger on its
/// name, which no put can make: the run's end record holds its completion and nothing else.
#[tokio::test]
async fn an_engine_event_creates_no_run() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    claim_of(&ledger, &["charge@v1"]).await.unwrap();
    // A read waits for every acknowledged fold, so the row lands after them.
    ledger.get_function("charge").await.unwrap();
    ledger
        .store
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO function_triggers VALUES ('charge', 'ironflowx.run.completed')",
            [],
        )
        .unwrap();
    let complete = ironflowx_execution::Command::Complete {
        lease: format!("{run}.1"),
        steps: 0,
        output: None,
    };
    execute(&ledger, complete).await.unwrap();
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, None);
    ledger.close().await;
    let entries = last_entries(dir.path());
    assert_eq!(entries.record.events[0].name, "ironflowx.run.completed");
    assert_eq!(entries.execution.len(), 1, "{entries:?}");
}

/// RUN-12, D100: 20 functions with the longest names and labels on one event name of the longest,
/// each with a run timeout, a 21st refused, then a batch of 100 such events at the 4 MiB batch
/// limit, the longest keys included: one record of 2,000 runs and their deadlines, under the 8 MiB
/// append cap.
#[tokio::test]
async fn a_full_batch_triggering_twenty_functions_each_is_one_record_under_the_cap() {
    use ironflowx_core::limits::{
        MAX_BATCH_BYTES, MAX_BATCH_EVENTS, MAX_EVENT_NAME_BYTES, MAX_FUNCTION_NAME_BYTES,
        MAX_IDEMPOTENCY_KEY_BYTES,
    };
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    let event = "e".repeat(MAX_EVENT_NAME_BYTES);
    let longest = |i: usize, c: char| {
        format!(
            "{i:02}{}",
            c.to_string().repeat(MAX_FUNCTION_NAME_BYTES - 2)
        )
    };
    for i in 0..21 {
        let ironflowx_execution::Command::PutFunction(mut timed) =
            put(&longest(i, 'f'), &longest(i, 'v'), &[&event])
        else {
            unreachable!()
        };
        timed.run_timeout_seconds = Some(31_622_400);
        let put = execute(&ledger, ironflowx_execution::Command::PutFunction(timed)).await;
        if i < 20 {
            put.unwrap();
        } else {
            let Err(SubmitError::Refused(r)) = put else {
                panic!("a 21st function was put: {put:?}");
            };
            assert_eq!(r.kind(), ErrorKind::ResourceExhausted);
        }
    }
    // Data of JSON strings, together exactly the batch's limit.
    let each = MAX_BATCH_BYTES / MAX_BATCH_EVENTS;
    let batch: Vec<_> = (0..MAX_BATCH_EVENTS)
        .map(|i| {
            let size = if i == 0 {
                MAX_BATCH_BYTES - each * (MAX_BATCH_EVENTS - 1)
            } else {
                each
            };
            Emit {
                data: Some(format!("\"{}\"", "d".repeat(size - 2)).into_bytes()),
                idempotency_key: Some(format!(
                    "{i:03}{}",
                    "k".repeat(MAX_IDEMPOTENCY_KEY_BYTES - 3)
                )),
                ..named(&event)
            }
        })
        .collect();
    let committed = ledger
        .submit(Submission::Events(Events::Batch(batch)), embedder())
        .await
        .unwrap();
    let items = items(committed.outcome);
    assert_eq!(items.len(), MAX_BATCH_EVENTS);
    assert!(
        items.iter().all(|i| matches!(i, ItemOutcome::New(_))),
        "{items:?}"
    );
    let runs: u64 = ledger
        .read(|v| {
            use ironflowx_execution::ExecutionView;
            v.last_run_sequence()
                .map_err(ironflowx_events::Error::Store)
        })
        .await
        .unwrap();
    assert_eq!(runs, 2_000);
    ledger.close().await;
    let log = SegmentLog::open(dir.path().join("log"), Options::default()).unwrap();
    let records = log.read(0, usize::MAX).unwrap();
    let last = records.last().unwrap();
    let decoded = record::decode(&last.payload).unwrap();
    let record::Decoded::Entries { entries, .. } = decoded else {
        panic!("a record of entries");
    };
    assert_eq!(
        (entries.record.events.len(), entries.execution.len()),
        (100, 4_000),
        "each run and its deadline"
    );
    // Every field here has a fixed length, so the record's is exact: architecture.md quotes it. The
    // append took it, so it is under the cap.
    assert_eq!(last.payload.len(), 5_056_720);
}

/// RUN-12, T10: a full fire, 500 runs of functions with the longest names and labels failed by
/// their run timeouts, is one record of 500 `RunFailed` entries and their end events, under the
/// 8 MiB append cap. Its maker is the longest embedder name, since only the engine crate can
/// submit as the engine.
#[tokio::test]
async fn a_full_fire_is_one_record_under_the_cap() {
    use ironflowx_core::limits::{
        MAX_EMBEDDER_NAME_BYTES, MAX_EVENT_NAME_BYTES, MAX_FUNCTION_NAME_BYTES,
    };
    use ironflowx_execution::{Command, FireLimit, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), new_env_ref(), clock.clone())
        .await
        .unwrap();
    let event = "e".repeat(MAX_EVENT_NAME_BYTES);
    let longest = |i: usize, c: char| {
        format!(
            "{i:02}{}",
            c.to_string().repeat(MAX_FUNCTION_NAME_BYTES - 2)
        )
    };
    for i in 0..20 {
        let Command::PutFunction(mut timed) = put(&longest(i, 'f'), &longest(i, 'v'), &[&event])
        else {
            unreachable!()
        };
        timed.run_timeout_seconds = Some(1);
        execute(&ledger, Command::PutFunction(timed)).await.unwrap();
    }
    let batch = vec![named(&event); 25];
    ledger
        .submit(Submission::Events(Events::Batch(batch)), embedder())
        .await
        .unwrap();
    clock.step(1_000);
    let longest_maker = SubmitAs::embedder(&"m".repeat(MAX_EMBEDDER_NAME_BYTES)).unwrap();
    let fire = Submission::Execution(Command::Fire {
        limit: FireLimit::MAX,
    });
    let committed = ledger.submit(fire, longest_maker).await.unwrap();
    let Outcome::Execution(fired) = committed.outcome else {
        panic!("{:?}", committed.outcome);
    };
    assert_eq!(
        fired,
        Answer::Fired {
            fired: 500,
            next_due: None
        },
        "the fire's answer"
    );
    ledger.close().await;
    let log = SegmentLog::open(dir.path().join("log"), Options::default()).unwrap();
    let records = log.read(0, usize::MAX).unwrap();
    let decoded: Vec<_> = records
        .iter()
        .map(|r| (r.payload.len(), record::decode(&r.payload).unwrap()))
        .collect();
    // What follows the emit's record, whose 25 events made the runs, is the fire's.
    let emit = decoded.iter().position(|(_, d)| {
        matches!(d, record::Decoded::Entries { entries, .. } if entries.record.events.len() == 25)
    });
    let fires = &decoded[emit.expect("the emit's record") + 1..];
    assert_eq!(fires.len(), 1, "the fire is one record");
    let (bytes, record::Decoded::Entries { entries, .. }) = &fires[0] else {
        panic!("a record of entries");
    };
    assert_eq!(
        (entries.record.events.len(), entries.execution.len()),
        (500, 500),
        "each run's failure and its end event"
    );
    // Every field here has a fixed length, so the record's is exact for this fixture, whose times
    // have 13 digits: architecture.md quotes it. The append took it, so it is under the cap.
    assert_eq!(*bytes, 333_232, "the fire's record");
}

/// The event a run names, lost from the read store, fails a claim of the run and the ledger, as any
/// store failure does.
#[tokio::test]
async fn a_lost_event_of_a_run_fails_its_claim() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    execute(&ledger, put("charge", "v1", &["order.placed"]))
        .await
        .unwrap();
    emit(&ledger, named("order.placed")).await.unwrap();
    ledger.get_function("charge").await.unwrap();
    let deleted = ledger
        .store
        .lock()
        .unwrap()
        .execute("DELETE FROM events", [])
        .unwrap();
    assert_eq!(deleted, 1);
    let cmd = ironflowx_execution::Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: None,
        wait_seconds: None,
    };
    assert_eq!(execute(&ledger, cmd).await, Err(SubmitError::Unavailable));
    assert_eq!(ledger.state(), LedgerState::Unavailable);
    ledger.close().await;
}

#[tokio::test]
async fn a_fork_with_contradictory_source_outcomes_appends_nothing() {
    use ironflowx_execution::{Command, ExecutionView as _};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 60).await.unwrap().to_string();
    execute(
        &ledger,
        Command::BeginStep {
            lease: lease.clone(),
            position: 1,
            name: "pay".into(),
            once: false,
            input: None,
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        },
    )
    .await
    .unwrap();
    execute(
        &ledger,
        Command::CompleteStep {
            lease,
            position: 1,
            output: Some(b"1".to_vec()),
        },
    )
    .await
    .unwrap();
    ledger.get_run(&run.to_string()).await.unwrap();
    ledger.close().await;
    let (_, watermark) = log_records(dir.path());
    for damage in [
        "UPDATE steps SET error_message='damaged'",
        "UPDATE steps SET error_code='orphan'",
        "UPDATE steps SET name=X'FF'",
        "UPDATE steps SET once='text'",
        "UPDATE steps SET execution=-1",
        "UPDATE steps SET failures=-1",
        "UPDATE steps SET input='text'",
        "UPDATE steps SET output='text'",
        "UPDATE steps SET error_message=X'FF'",
        "UPDATE steps SET output=NULL, error_message='failed', error_step_position=-1",
        "UPDATE steps SET output=NULL, error_message='failed', error_step_name=X'FF'",
        "UPDATE steps SET output=NULL, error_message='failed', error_step_position=1,
                          error_step_name=X'FF'",
        "UPDATE steps SET output=NULL, error_message='failed', error_step_position=1",
        "UPDATE steps SET output=NULL, error_message='failed', error_step_name='pay'",
        "UPDATE steps SET output=NULL, error_message='failed', error_step_position=-1,
                          error_step_name='pay'",
    ] {
        let ledger = open(dir.path(), env).await;
        let journal_count = |db: &rusqlite::Connection| {
            db.query_row(
                "SELECT COUNT(*) FROM journal WHERE run_id=?1",
                [run.to_string()],
                |r| r.get::<_, u64>(0),
            )
            .unwrap()
        };
        let entries = {
            let db = ledger.store.lock().unwrap();
            assert_eq!(db.execute(damage, []).unwrap(), 1);
            journal_count(&db)
        };
        let fork = Command::Fork {
            run_id: run.to_string(),
            from_step: 2,
            code: None,
            idempotency_key: None,
        };
        assert_eq!(execute(&ledger, fork).await, Err(SubmitError::Unavailable));
        {
            let db = ledger.store.lock().unwrap();
            assert_eq!(ReadStore(&db).last_run_sequence().unwrap(), 1);
            assert_eq!(journal_count(&db), entries);
        }
        ledger.close().await;
        assert_eq!(log_records(dir.path()).1, watermark);
        // Repeat against a clean projection of the same durable records.
        std::fs::remove_file(dir.path().join("read.db")).unwrap();
    }
}

/// A started run's row with no input and no event reads as neither: the read store has failed,
/// and so has the ledger, rather than answer an empty input.
#[tokio::test]
async fn a_run_row_with_neither_input_nor_event_fails_the_ledger() {
    row_of_a_started_run_fails_the_ledger("UPDATE runs SET input = NULL").await;
}

/// A started run's row that names an event too holds both, which does not read: the read store
/// has failed, and so has the ledger, rather than claim the run with an event that did not create
/// it.
#[tokio::test]
async fn a_run_row_with_both_input_and_event_fails_the_ledger() {
    row_of_a_started_run_fails_the_ledger(
        "UPDATE runs SET event_id = (SELECT id FROM events LIMIT 1)",
    )
    .await;
}

/// A started run, its row changed by `sql` below the rules: a read of it fails the ledger.
async fn row_of_a_started_run_fails_the_ledger(sql: &str) {
    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    emit(&ledger, named("unrelated")).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    ledger.get_run(&run.to_string()).await.unwrap();
    let changed = ledger.store.lock().unwrap().execute(sql, []).unwrap();
    assert_eq!(changed, 1);
    assert_eq!(
        ledger.get_run(&run.to_string()).await,
        Err(ReadError::Unavailable)
    );
    assert_eq!(ledger.state(), LedgerState::Unavailable);
    ledger.close().await;
}

/// RUN-14, D104, against the real failure: a run failed by its tenth lost lease appends
/// `ironflowx.run.failed` in the claim's record, and it creates no run, even when the read store
/// holds a trigger on its name, which no put can make.
#[tokio::test]
async fn a_run_failed_by_lost_leases_creates_no_run() {
    use ironflowx_execution::{Command, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), new_env_ref(), clock.clone())
        .await
        .unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    started(&ledger, "charge").await;
    // A read waits for every acknowledged fold, so the row lands after them.
    ledger.get_function("charge").await.unwrap();
    ledger
        .store
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO function_triggers VALUES ('charge', 'ironflowx.run.failed')",
            [],
        )
        .unwrap();
    let claim = || Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    for execution in 1..=10 {
        let Answer::Claimed(Some(_)) = execute(&ledger, claim()).await.unwrap() else {
            panic!("claim {execution} takes the run");
        };
        clock.step(10_000);
    }
    // The tenth loss fails the run, so the claim finds nothing.
    assert_eq!(
        execute(&ledger, claim()).await.unwrap(),
        Answer::Claimed(None)
    );
    ledger.close().await;
    let entries = last_entries(dir.path());
    assert_eq!(entries.record.events[0].name, "ironflowx.run.failed");
    // A run created in the failure's record would be a third entry; the claim above cannot see it.
    assert_eq!(
        entries.execution.len(),
        2,
        "a loss and a failure: {entries:?}"
    );
}

/// A claim that ends two runs at their tenth loss appends both failures and their events in
/// one record, with consecutive event sequences (RUN-14).
#[tokio::test]
async fn a_claim_that_fails_two_runs_sequences_both_events() {
    use ironflowx_execution::{Command, Entry, Outcome as Answer};

    const CODE: &str = "ironflowx.executor_lost";
    const MESSAGE: &str = "the run lost 10 leases in a row without progress";

    let dir = tempfile::tempdir().unwrap();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), new_env_ref(), clock.clone())
        .await
        .unwrap();
    emit(&ledger, named("unrelated")).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let runs = [
        started(&ledger, "charge").await,
        started(&ledger, "charge").await,
    ];
    let claim = Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: Some(0),
    };
    for execution in 1..=10 {
        for run in runs {
            let Answer::Claimed(Some(taken)) = execute(&ledger, claim.clone()).await.unwrap()
            else {
                panic!("claim {execution} takes {run}");
            };
            assert_eq!((taken.lease.run, taken.lease.execution), (run, execution));
        }
        clock.step(10_000);
    }
    assert_eq!(
        execute(&ledger, claim).await.unwrap(),
        Answer::Claimed(None)
    );
    for run in runs {
        let folded = ledger.get_run(&run.to_string()).await.unwrap();
        assert_eq!(
            (folded.status, folded.lost_leases),
            (crate::Status::Failed, 10)
        );
    }
    ledger.close().await;
    let entries = last_entries(dir.path());
    let actual: Vec<_> = entries
        .record
        .events
        .iter()
        .map(|event| (event.name.as_str(), event.sequence))
        .collect();
    assert_eq!(
        actual,
        [("ironflowx.run.failed", 2), ("ironflowx.run.failed", 3)],
        "failure event sequences"
    );
    assert_eq!(entries.execution.len(), 4, "two losses and two failures");
    for ((pair, event), run) in entries
        .execution
        .as_chunks::<2>()
        .0
        .iter()
        .zip(&entries.record.events)
        .zip(runs)
    {
        assert_eq!(
            pair[0],
            Entry::LeaseLost {
                run,
                lost_leases: 10
            }
        );
        let mut written = Vec::new();
        ironflowx_execution::encode(&pair[1], &mut written);
        // Kind 10 carries the run ID, error code and message as length-prefixed strings.
        let mut expected = vec![10];
        for field in [run.to_string().as_str(), CODE, MESSAGE] {
            expected.extend_from_slice(&u32::try_from(field.len()).unwrap().to_le_bytes());
            expected.extend_from_slice(field.as_bytes());
        }
        assert_eq!(written, expected, "failure entry for {run}");
        let data = format!(
            r#"{{"run_id":"{run}","function":"charge","code":"v1","error":{{"code":"{CODE}","message":"{MESSAGE}"}}}}"#
        );
        assert_eq!(event.data, data.as_bytes(), "failure event for {run}");
    }
}

fn run_filter(
    function: Option<&str>,
    status: Option<crate::Status>,
    event: Option<String>,
) -> crate::RunFilter {
    crate::RunFilter {
        function: function.map(str::to_owned),
        status,
        event_id: event,
        ..crate::RunFilter::default()
    }
}

/// The run IDs of a page, in order.
fn run_ids(page: &crate::RunPage) -> Vec<ironflowx_core::RunId> {
    page.runs.iter().map(|r| r.id).collect()
}

/// D102: a start's key is its own space, beside the events' keys. It commits in the record of the
/// run it created, right after it; a repeat answers that run and appends nothing, after a reopen
/// and a rebuilt read store too; another function's start with it is `Conflict`.
#[tokio::test]
async fn a_start_key_names_its_run_across_reopen_and_rebuild() {
    use ironflowx_execution::{Entry, Origin, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    execute(&ledger, put("refund", "v1", &[])).await.unwrap();
    emit(&ledger, keyed("order.placed", "k-1")).await.unwrap();
    let keyed = start_with("charge", Some(br#"{"order":  7}"#), Some("k-1"));
    let Answer::RunStarted {
        run,
        duplicate: false,
    } = execute(&ledger, keyed.clone()).await.unwrap()
    else {
        panic!("a new run, whatever the events' keys");
    };
    ledger.close().await;
    let entries = last_entries(dir.path());
    let records = log_records(dir.path()).0.len();
    let ledger = open(dir.path(), env).await;
    assert!(entries.record.events.is_empty(), "a start stores no event");
    assert_eq!(entries.execution.len(), 2);
    assert_eq!(
        entries.execution[0],
        Entry::RunCreated {
            run,
            sequence: 1,
            function: "charge".into(),
            code: "v1".into(),
            origin: Origin::Input(br#"{"order":  7}"#.to_vec()),
        }
    );
    assert_eq!(
        entries.execution[1],
        Entry::StartKey {
            key: "k-1".into(),
            run
        }
    );
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!(read.origin, Origin::Input(br#"{"order":  7}"#.to_vec()));
    let first = Answer::RunStarted {
        run,
        duplicate: true,
    };
    assert_eq!(execute(&ledger, keyed.clone()).await.unwrap(), first);
    ledger.close().await;
    assert_eq!(
        log_records(dir.path()).0.len(),
        records,
        "a repeat appends nothing"
    );
    for rebuild in [false, true] {
        if rebuild {
            std::fs::remove_file(dir.path().join("read.db")).unwrap();
        }
        let ledger = open(dir.path(), env).await;
        let other = start_with("charge", Some(b"2"), Some("k-1"));
        assert_eq!(execute(&ledger, other).await.unwrap(), first, "{rebuild}");
        let Err(SubmitError::Refused(r)) =
            execute(&ledger, start_with("refund", None, Some("k-1"))).await
        else {
            panic!("another function's start took the key");
        };
        assert_eq!(r.kind(), ErrorKind::Conflict, "{rebuild}");
        let all = ledger
            .list_runs(crate::RunFilter::default(), None, None)
            .await
            .unwrap();
        assert_eq!(run_ids(&all), [run], "{rebuild}");
        ledger.close().await;
    }
}

/// D102, O10: a fork's key is a start key. It commits in the fork's record, right after the
/// `RunForked`; a repeat fork, and a start of the same function, answer the
/// fork's run and append nothing, after a reopen and a rebuilt read store too; another
/// function's start with it is `Conflict`.
#[tokio::test]
async fn a_fork_key_names_its_run_across_reopen_and_rebuild() {
    use ironflowx_execution::{Command, Entry, ForkSource, Outcome as Answer, RunForked};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    execute(&ledger, put("refund", "v1", &[])).await.unwrap();
    let Answer::RunStarted { run: source, .. } = execute(&ledger, start_with("charge", None, None))
        .await
        .unwrap()
    else {
        panic!("a source");
    };
    let fork = |from_step| Command::Fork {
        run_id: source.to_string(),
        from_step,
        code: None,
        idempotency_key: Some("k-3".into()),
    };
    let Answer::RunStarted {
        run,
        duplicate: false,
    } = execute(&ledger, fork(1)).await.unwrap()
    else {
        panic!("a new fork");
    };
    ledger.close().await;
    let entries = last_entries(dir.path());
    let records = log_records(dir.path()).0.len();
    let forked = Entry::RunForked(RunForked {
        run,
        sequence: 2,
        function: "charge".into(),
        code: "v1".into(),
        source: ForkSource {
            run_id: source,
            step: 1,
        },
        origins: Vec::new(),
    });
    let key = Entry::StartKey {
        key: "k-3".into(),
        run,
    };
    assert_eq!(entries.execution, [forked, key]);
    let first = Answer::RunStarted {
        run,
        duplicate: true,
    };
    for rebuild in [false, true] {
        if rebuild {
            std::fs::remove_file(dir.path().join("read.db")).unwrap();
        }
        let ledger = open(dir.path(), env).await;
        assert_eq!(execute(&ledger, fork(1)).await.unwrap(), first, "{rebuild}");
        let start = start_with("charge", Some(b"2"), Some("k-3"));
        assert_eq!(execute(&ledger, start).await.unwrap(), first, "{rebuild}");
        let Err(SubmitError::Refused(r)) =
            execute(&ledger, start_with("refund", None, Some("k-3"))).await
        else {
            panic!("another function's start took the fork's key");
        };
        assert_eq!(
            (r.kind(), r.reason()),
            (ErrorKind::Conflict, Some("idempotency_key_other_function")),
            "{rebuild}"
        );
        let all = ledger
            .list_runs(crate::RunFilter::default(), None, None)
            .await
            .unwrap();
        assert_eq!(run_ids(&all), [run, source], "{rebuild}");
        ledger.close().await;
    }
    assert_eq!(
        log_records(dir.path()).0.len(),
        records,
        "a repeat appends nothing"
    );
}

/// Runs list from the read store newest first, by each filter alone and all together, each as
/// `get_run` reads it less its input and output; a cursor stays valid across a reopen and a rebuilt
/// read store, and another incarnation's is refused.
#[tokio::test]
async fn runs_list_by_filter_across_reopen_and_rebuild() {
    use crate::Status;
    use ironflowx_execution::{Command, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    let empty = ledger
        .list_runs(crate::RunFilter::default(), None, None)
        .await
        .unwrap();
    assert_eq!((empty.runs.len(), empty.next), (0, None));
    execute(&ledger, put("charge", "v1", &["order.placed"]))
        .await
        .unwrap();
    execute(&ledger, put("refund", "v1", &["order.placed"]))
        .await
        .unwrap();
    let event = emit(&ledger, named("order.placed")).await.unwrap();
    // Runs 1 (charge) and 2 (refund) of the event; 3 to 6 started, charge and refund in turn.
    let mut runs: Vec<_> = Vec::new();
    for f in ["charge", "refund", "charge", "refund"] {
        runs.push(started(&ledger, f).await);
    }
    // The claims take run 1, left running, then run 3, which completes.
    let one = claim_of(&ledger, &["charge@v1"]).await.unwrap();
    let three = claim_of(&ledger, &["charge@v1"]).await.unwrap();
    assert_eq!(three, runs[0]);
    let complete = Command::Complete {
        lease: format!("{three}.1"),
        steps: 0,
        output: Some(b"{}".to_vec()),
    };
    assert!(matches!(
        execute(&ledger, complete).await.unwrap(),
        Answer::RunEnded(_)
    ));
    let all = ledger
        .list_runs(crate::RunFilter::default(), None, None)
        .await
        .unwrap();
    let two = all.runs[4].id;
    let mut ids = vec![one, two];
    ids.extend(&runs);
    ids.reverse();
    assert_eq!(run_ids(&all), ids, "newest first");
    for listed in &all.runs {
        let run = ledger.get_run(&listed.id.to_string()).await.unwrap();
        let expected = crate::RunSummary {
            id: run.id,
            sequence: run.sequence,
            function: run.function,
            code: run.code,
            status: run.status,
            event: match run.origin {
                ironflowx_execution::Origin::Event(id) => Some(id),
                ironflowx_execution::Origin::Input(_) => None,
            },
            created_at: run.created_at,
            created_by: run.created_by,
            due_at: run.due_at,
            execution: run.execution,
            lease_until: run.lease_until,
            lost_leases: run.lost_leases,
            steps: run.steps,
            step: run.step,
            error: run.error.map(|e| crate::ListedError {
                code: e.code,
                step: e.step,
            }),
            ended_at: run.ended_at,
            body_failures: run.body_failures,
        };
        assert_eq!(*listed, expected);
    }
    let event = Some(event.to_string());
    let cases = [
        (
            run_filter(Some("charge"), None, None),
            vec![runs[2], runs[0], one],
        ),
        (
            run_filter(None, Some(Status::Completed), None),
            vec![runs[0]],
        ),
        (run_filter(None, Some(Status::Running), None), vec![one]),
        (
            run_filter(None, Some(Status::Queued), None),
            vec![runs[3], runs[2], runs[1], two],
        ),
        (run_filter(None, None, event.clone()), vec![two, one]),
        (
            run_filter(Some("charge"), Some(Status::Running), event.clone()),
            vec![one],
        ),
        (
            run_filter(Some("charge"), Some(Status::Queued), event.clone()),
            vec![],
        ),
        (run_filter(Some("nobody"), None, None), vec![]),
        (run_filter(None, None, Some("not-an-id".into())), vec![]),
    ];
    for (filter, expected) in &cases {
        let page = ledger.list_runs(filter.clone(), None, None).await.unwrap();
        assert_eq!(run_ids(&page), *expected, "{filter:?}");
    }
    let first = ledger
        .list_runs(crate::RunFilter::default(), 4.try_into().ok(), None)
        .await
        .unwrap();
    assert_eq!(run_ids(&first), ids[..4]);
    assert_eq!(first.next, Some(format!("{}.3", env.token())));
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    let rest = ledger
        .list_runs(
            crate::RunFilter::default(),
            4.try_into().ok(),
            first.next.as_deref(),
        )
        .await
        .unwrap();
    assert_eq!(
        (run_ids(&rest), rest.next.clone()),
        (ids[4..].to_vec(), None)
    );
    for (filter, expected) in &cases {
        let page = ledger.list_runs(filter.clone(), None, None).await.unwrap();
        assert_eq!(run_ids(&page), *expected, "rebuilt: {filter:?}");
    }
    let rebuilt = ledger
        .list_runs(crate::RunFilter::default(), None, None)
        .await
        .unwrap();
    assert_eq!(rebuilt, all, "rebuilt alike");
    ledger.close().await;

    let other = tempfile::tempdir().unwrap();
    let ledger = open(other.path(), new_env_ref()).await;
    let Err(ReadError::Refused(r)) = ledger
        .list_runs(crate::RunFilter::default(), None, first.next.as_deref())
        .await
    else {
        panic!("another incarnation's cursor was accepted");
    };
    assert_eq!(
        (r.kind(), r.message()),
        (ErrorKind::Invalid, "invalid cursor")
    );
    ledger.close().await;
}

/// A run row a list cannot read, one with both an input and an event's ID, or neither, or an
/// error's step position without its name, fails the list, and the ledger, rather than drop out of
/// a page or show an invented step.
#[tokio::test]
async fn a_run_the_read_store_cannot_list_fails_the_list() {
    for (why, sql) in [
        ("both", "UPDATE runs SET event_id = (SELECT id FROM events)"),
        ("neither", "UPDATE runs SET input = NULL"),
        // A code without a message: a store that tells an error by its message has failed.
        (
            "a code without a message",
            "UPDATE runs SET error_code = 'x'",
        ),
        // An error's step position without its name (Astra, post-round-2 check).
        (
            "a step without its name",
            "UPDATE runs SET error_code = 'x', error_message = 'm', error_step_position = 1",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let env = new_env_ref();
        let ledger = open(dir.path(), env).await;
        execute(&ledger, put("charge", "v1", &[])).await.unwrap();
        emit(&ledger, named("a")).await.unwrap();
        started(&ledger, "charge").await;
        ledger.close().await;
        let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
        conn.execute(sql, []).unwrap();
        drop(conn);
        let ledger = open(dir.path(), env).await;
        assert_eq!(
            ledger
                .list_runs(crate::RunFilter::default(), None, None)
                .await,
            Err(ReadError::Unavailable),
            "{why}"
        );
        // The ledger has failed, not only the list (Sol, post-round-2 check).
        assert_eq!(ledger.state(), LedgerState::Unavailable, "{why}");
        ledger.close().await;
    }
}

/// A start key whose run the read store lacks fails the start, and the ledger, rather than start
/// a second run under it.
#[tokio::test]
async fn a_start_key_without_its_run_fails_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    execute(&ledger, start_with("charge", None, Some("k-1")))
        .await
        .unwrap();
    ledger.close().await;
    let conn = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    conn.execute("DELETE FROM runs", []).unwrap();
    drop(conn);
    let records = log_records(dir.path()).0.len();
    let ledger = open(dir.path(), env).await;
    let again = execute(&ledger, start_with("charge", None, Some("k-1"))).await;
    assert!(matches!(again, Err(SubmitError::Unavailable)), "{again:?}");
    assert_eq!(
        ledger.get_function("charge").await,
        Err(ReadError::Unavailable)
    );
    ledger.close().await;
    assert_eq!(log_records(dir.path()).0.len(), records, "no second run");
}

/// Every record of the log in `dir`, as stored, and its watermark.
fn log_bytes(dir: &Path) -> (Vec<Vec<u8>>, u64) {
    let log = SegmentLog::open(dir.join("log"), Options::default()).unwrap();
    let records = log.read(0, usize::MAX).unwrap();
    (
        records.into_iter().map(|r| r.payload).collect(),
        log.watermark(),
    )
}

/// A claim of charge@v1 with a lease of `seconds`.
fn claim_for(seconds: u32) -> ironflowx_execution::Command {
    ironflowx_execution::Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(seconds),
        wait_seconds: None,
    }
}

/// What a claim answered: its lease, if any.
async fn claimed_lease(ledger: &Ledger, seconds: u32) -> Option<ironflowx_core::Lease> {
    match execute(ledger, claim_for(seconds)).await.unwrap() {
        ironflowx_execution::Outcome::Claimed(claim) => claim.map(|c| c.lease),
        other => panic!("a claim answered {other:?}"),
    }
}

/// RUN-18: an open after ten lease lengths lapses no lease. It appends nothing, the run reads as
/// it did, and a claim takes the run only once the lease's whole length has passed from the open:
/// not at its last protected millisecond, and at the next. A waiting claim's read naps until then.
/// The future time is the open's own: the clock is stepped past the deadline while it is closed.
#[tokio::test]
async fn an_open_lapses_no_lease() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 10).await.expect("a due run");
    let before = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!(before.lease_until, Some(Timestamp::from_millis(T + 10_000)));
    ledger.close().await;
    let log = log_bytes(dir.path());
    clock.step(10 * 10_000);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(ledger.get_run(&run.to_string()).await.unwrap(), before);
    let waiting = ledger.claimable(&claim_for(10), &clock).await.unwrap();
    assert_eq!(waiting, Some(Duration::from_secs(10)));
    clock.step(9_999);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    ledger.close().await;
    assert_eq!(
        log_bytes(dir.path()),
        log,
        "the open and an empty claim append nothing"
    );
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    // That open, at T + 109.999 s, protects the lease 10 seconds more: a second open before the
    // first's protection ends starts it again.
    clock.step(1);
    assert_eq!(
        claimed_lease(&ledger, 10).await,
        None,
        "the second open protects it"
    );
    clock.step(9_998);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    clock.step(1);
    let taken = claimed_lease(&ledger, 10)
        .await
        .expect("the protection ended");
    assert_eq!((taken.run, taken.execution), (lease.run, 2));
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!((read.lost_leases, read.execution), (1, 2));
    ledger.close().await;
}

/// RUN-18: an executor that gives its run back after an open makes it claimable at once; the
/// open delays only a run that is still `running`.
#[tokio::test]
async fn a_run_given_back_after_an_open_is_claimed_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 60).await.expect("a due run");
    ledger.close().await;
    clock.step(HOUR);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(
        claimed_lease(&ledger, 60).await,
        None,
        "the open protects it"
    );
    let release = ironflowx_execution::Command::Release {
        lease: lease.to_string(),
    };
    execute(&ledger, release).await.unwrap();
    let again = claimed_lease(&ledger, 60)
        .await
        .expect("a released run is due at once");
    assert_eq!((again.run, again.execution), (lease.run, 2));
    let read = ledger.get_run(&lease.run.to_string()).await.unwrap();
    assert_eq!(read.lost_leases, 0, "a release counts no lost lease");
    ledger.close().await;
}

/// RUN-18 with RUN-9: a run at its ninth lost lease keeps that count across an open, and fails at
/// the next loss, once the open's protection has ended.
#[tokio::test]
async fn a_lost_lease_count_is_kept_across_an_open() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await.to_string();
    for _ in 0..10 {
        claimed_lease(&ledger, 10).await.expect("the run is taken");
        clock.step(10_000);
    }
    assert_eq!(ledger.get_run(&run).await.unwrap().lost_leases, 9);
    ledger.close().await;
    clock.step(HOUR);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let read = ledger.get_run(&run).await.unwrap();
    assert_eq!(
        (read.status, read.lost_leases),
        (ironflowx_execution::Status::Running, 9)
    );
    clock.step(9_999);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    assert_eq!(
        ledger.get_run(&run).await.unwrap(),
        read,
        "the open's protection holds"
    );
    clock.step(1);
    assert_eq!(
        claimed_lease(&ledger, 10).await,
        None,
        "the tenth loss fails it"
    );
    let failed = ledger.get_run(&run).await.unwrap();
    let code = failed.error.as_ref().and_then(|e| e.code.as_deref());
    assert_eq!(
        (failed.status, failed.lost_leases, code),
        (
            ironflowx_execution::Status::Failed,
            10,
            Some("ironflowx.executor_lost")
        )
    );
    ledger.close().await;
}

/// RUN-18: an open of a sealed log, with a running run in it, appends nothing and serves reads.
#[tokio::test]
async fn an_open_of_a_sealed_log_appends_nothing_and_serves_reads() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await.to_string();
    claimed_lease(&ledger, 10).await.expect("a due run");
    let before = ledger.get_run(&run).await.unwrap();
    ledger.close().await;
    SegmentLog::open(dir.path().join("log"), Options::default())
        .unwrap()
        .seal()
        .unwrap();
    let log = log_bytes(dir.path());
    clock.step(HOUR);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(ledger.get_run(&run).await.unwrap(), before);
    ledger.close().await;
    assert_eq!(log_bytes(dir.path()), log);
}

/// RUN-10: a clock set back delays reclaim until it passes the last committed time. The lease is
/// taken with the clock an hour ahead, so its deadline is a real future time; set back, the event
/// clock stands at the last record, and the run is claimed only once the clock passes the
/// deadline: not a millisecond before. A waiting claim's read naps by the clock's distance.
#[tokio::test]
async fn a_clock_set_back_delays_reclaim_until_it_passes_the_last_committed_time() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    started(&ledger, "charge").await;
    clock.step(HOUR);
    let lease = claimed_lease(&ledger, 10).await.expect("a due run");
    clock.step(-HOUR);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    let waiting = ledger.claimable(&claim_for(10), &clock).await.unwrap();
    assert_eq!(waiting, Some(Duration::from_millis(3_610_000)));
    clock.step(HOUR + 9_999);
    assert_eq!(
        claimed_lease(&ledger, 10).await,
        None,
        "its deadline is ahead"
    );
    clock.step(1);
    let taken = claimed_lease(&ledger, 10)
        .await
        .expect("its deadline is reached");
    assert_eq!((taken.run, taken.execution), (lease.run, 2));
    ledger.close().await;
}

/// RUN-11: deleting `read.db` and reopening answers every run read the same: a queued run, one
/// released, a running one, a completed one, and one failed by its tenth lost lease.
#[tokio::test]
async fn a_rebuilt_read_store_reads_runs_in_each_status_the_same() {
    use ironflowx_execution::{Command, Status};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    for name in ["queued", "released", "running", "completed", "failed"] {
        execute(&ledger, put(name, "v1", &[])).await.unwrap();
    }
    let lease_of = async |name: &str, seconds| {
        let cmd = Command::Claim {
            functions: vec![format!("{name}@v1")],
            lease_seconds: Some(seconds),
            wait_seconds: None,
        };
        match execute(&ledger, cmd).await.unwrap() {
            ironflowx_execution::Outcome::Claimed(Some(c)) => c.lease,
            other => panic!("a claim of {name} answered {other:?}"),
        }
    };
    let mut runs = Vec::new();
    for name in ["queued", "released", "running", "completed", "failed"] {
        runs.push(started(&ledger, name).await.to_string());
    }
    let released = lease_of("released", 60).await;
    clock.step(1_000);
    execute(
        &ledger,
        Command::Release {
            lease: released.to_string(),
        },
    )
    .await
    .unwrap();
    lease_of("running", 900).await;
    let completed = lease_of("completed", 60).await;
    let complete = Command::Complete {
        lease: completed.to_string(),
        steps: 0,
        output: Some(b"{\"ok\":true}".to_vec()),
    };
    execute(&ledger, complete).await.unwrap();
    for _ in 0..10 {
        lease_of("failed", 10).await;
        clock.step(10_000);
    }
    let cmd = Command::Claim {
        functions: vec!["failed@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    execute(&ledger, cmd).await.unwrap();
    let mut read = Vec::new();
    for run in &runs {
        read.push(ledger.get_run(run).await.unwrap());
    }
    let statuses: Vec<_> = read.iter().map(|r| r.status).collect();
    use Status::{Completed, Failed, Queued, Running};
    assert_eq!(statuses, [Queued, Queued, Running, Completed, Failed]);
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    for (run, before) in runs.iter().zip(&read) {
        assert_eq!(&ledger.get_run(run).await.unwrap(), before);
    }
    ledger.close().await;
}

/// RUN-18, the claim's order: after an open, a lapsed lease is due when it may be taken, the
/// later of its deadline and the open's time plus its length, not at its deadline. A lease of
/// 10 s taken at T lapses at T + 10 s; an open at T + 5 s protects it until T + 15 s, so a run
/// started at T + 12 s is due first.
#[tokio::test]
async fn after_an_open_a_lapsed_lease_is_due_when_it_may_be_taken() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let first = started(&ledger, "charge").await;
    claimed_lease(&ledger, 10).await.expect("a due run");
    ledger.close().await;
    clock.step(5_000);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    clock.step(7_000);
    let second = started(&ledger, "charge").await;
    clock.step(3_000);
    let taken = claimed_lease(&ledger, 10).await.expect("both are due");
    assert_eq!(taken.run, second, "the started run was due first");
    let taken = claimed_lease(&ledger, 10).await.expect("the lapsed lease");
    assert_eq!((taken.run, taken.execution), (first, 2));
    ledger.close().await;
}

/// One row per entry kind: its pattern, the byte it is stored with, and the step of
/// `a_restart_after_a_record_of_each_entry_kind_keeps_or_rebuilds_its_read_store` whose record
/// holds it. The table makes both `entry_kind`, an exhaustive match, and `KINDS`, which the test
/// checks step by step, so a new `Entry` variant does not compile until it has a row, and a row
/// fails until its step makes a record that holds it. A new kind distinguished by a guard (kind 13,
/// a `RunFailed` that names a step, beside kind 10) needs a guarded row by hand. The other row
/// already makes the match exhaustive.
macro_rules! entry_kinds {
    ($($pattern:pat $(if $guard:expr)? => $kind:literal at step $step:literal,)*) => {
        /// The kind byte each entry is stored with.
        fn entry_kind(entry: &ironflowx_execution::Entry) -> u8 {
            use ironflowx_execution::{Entry, Origin};
            match entry {
                $($pattern $(if $guard)? => $kind,)*
            }
        }

        /// Each kind and the step whose record holds it; kind 0, an event, is the ledger's own.
        const KINDS: &[(u8, usize)] = &[(0, 0), $(($kind, $step),)*];
    };
}

entry_kinds! {
    Entry::FunctionPut(_) => 1 at step 1,
    Entry::RunCreated { origin: Origin::Input(_), .. } => 2 at step 2,
    Entry::Claimed { .. } => 3 at step 4,
    Entry::StepBegan { .. } => 4 at step 6,
    Entry::StepCompleted { .. } => 5 at step 7,
    Entry::RunCompleted(_) => 6 at step 8,
    Entry::LeaseRenewed { .. } => 7 at step 5,
    Entry::LeaseLost { .. } => 8 at step 12,
    Entry::Released { .. } => 9 at step 10,
    // The more specific forms precede their coded fallback.
    Entry::RunFailed(f) if f.error().code.is_none() => 15 at step 35,
    Entry::RunFailed(f) if f.error().step.is_some() => 13 at step 28,
    Entry::RunFailed(_) => 10 at step 21,
    Entry::RunCreated { origin: Origin::Event(_), .. } => 11 at step 3,
    Entry::StepFailed { error, .. } if error.code.is_none() => 14 at step 34,
    Entry::StepFailed { .. } => 12 at step 27,
    Entry::RetryScheduled { .. } => 16 at step 31,
    Entry::TerminalFailureReported { body: true, .. } => 17 at step 35,
    Entry::TerminalFailureReported { body: false, .. } => 18 at step 40,
    Entry::StartKey { .. } => 19 at step 41,
    Entry::RunForked(_) => 21 at step 42,
    Entry::RunRelabelled { .. } => 22 at step 43,
    Entry::SleepScheduled { .. } => 26 at step 45,
    Entry::FunctionTimeouts { .. } => 23 at step 46,
    Entry::RunDeadline { .. } => 24 at step 47,
    Entry::StepDeadline { .. } => 25 at step 52,
}

/// The kinds of the entries of the log's last record, events as 0, in order.
fn last_record_kinds(dir: &Path) -> (Vec<u8>, uuid::Uuid) {
    let (records, _) = log_records(dir);
    let Some(record::Decoded::Entries { id, entries, .. }) = records.last() else {
        panic!("a record of entries");
    };
    let mut kinds = vec![0; entries.record.events.len()];
    for stored in &entries.execution {
        let mut bytes = Vec::new();
        ironflowx_execution::encode(stored, &mut bytes);
        kinds.push(bytes[0]);
    }
    (kinds, *id)
}

/// What a restart must read the same: every event, whole, every run the store holds, by
/// `get_run`, in creation order, every page of `list_runs`, and every start key with its run.
async fn snapshot(ledger: &Ledger) -> Snapshot {
    // A read first: it waits for every acknowledged record to be folded, which the store's own
    // connection, read below, does not.
    let events = all(ledger).await.unwrap();
    let ids: Vec<String> = {
        let conn = ledger.store.lock().unwrap();
        let mut ids = conn
            .prepare("SELECT id FROM runs ORDER BY sequence")
            .unwrap();
        ids.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let mut runs = Vec::new();
    for id in &ids {
        runs.push(ledger.get_run(id).await.unwrap());
    }
    let listed = ledger
        .list_runs(crate::RunFilter::default(), 200.try_into().ok(), None)
        .await
        .unwrap();
    assert_eq!(listed.next, None, "one page holds them");
    let keys = {
        let conn = ledger.store.lock().unwrap();
        let mut keys = conn
            .prepare("SELECT key, run_id FROM run_start_keys ORDER BY key")
            .unwrap();
        keys.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    (events, runs, listed.runs, keys, step_rows(ledger))
}

/// Each step's run, position and stored deadline, raw: a rebuild must fold them as the live store
/// did, a deadline an ended run cleared included.
fn step_rows(ledger: &Ledger) -> Vec<(String, u32, Option<i64>)> {
    let conn = ledger.store.lock().unwrap();
    let mut rows = conn
        .prepare("SELECT run_id, position, deadline FROM steps ORDER BY run_id, position")
        .unwrap();
    rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// Events, runs, listed runs, start keys and step rows, as `snapshot` reads them.
type Snapshot = (
    Vec<Event>,
    Vec<ironflowx_execution::Run>,
    Vec<crate::RunSummary>,
    Vec<(String, String)>,
    Vec<(String, u32, Option<i64>)>,
);

/// LED-8, LED-12 extended (D117): after a record that holds each entry kind, a restart keeps the
/// read store whose last record ID matches the log's record at its position, and rebuilds one
/// whose ID does not; either way it reads every event and run the same, and appends nothing. Each
/// execution step is decided first against the read store, so each entry it holds goes through
/// `entry_kind`, whose kinds the stored record must hold; each kind's row in `entry_kinds!` names
/// the step whose record holds it.
#[tokio::test]
async fn a_restart_after_a_record_of_each_entry_kind_keeps_or_rebuilds_its_read_store() {
    use ironflowx_execution::{Command, Draws, Outcome as Answer};
    enum Step {
        Emit(&'static str),
        Execute(Command),
    }
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let mut ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    // The clock only goes on here, so the ledger opens at its reading then.
    let mut opened = T;
    let mut runs: Vec<String> = Vec::new();
    let mut held: Vec<Vec<u8>> = Vec::new();
    let mut lease = String::new();
    let heartbeat = |lease: &str| Command::Heartbeat {
        leases: vec![lease.to_owned()],
    };
    // The triggered run is claimed at step 11, then loses ten 10 s leases, the tenth failing it.
    // A third run, from step 22, leaves a once step open, so its next execution's begin fails
    // the step (step 27) and a begin under another name fails the run, naming the step (28).
    // Step 41 starts a run with a key, step 42 forks the first run, and step 43 relabels the fork.
    // Step 44 claims the keyed run, and its step 1 sleeps at step 45. Step 46 puts "charge" with
    // a run timeout, step 47 starts a run of it, and step 48 fires once that run is due, which
    // also makes the sleep due. Step 49 puts "charge" with a step timeout, step 50 claims the
    // slept run, whose sleep completes at step 51; step 52 begins step 2 with a 5 s timeout, and
    // step 53 fires once the begin's 10 s lease has passed, retrying it as timed out.
    for i in 0..54 {
        let step = match i {
            0 => Step::Emit("a"),
            1 => Step::Execute(put("charge", "v1", &["order.placed"])),
            2 => Step::Execute(start("charge")),
            3 => Step::Emit("order.placed"),
            4 => Step::Execute(claim_for(10)),
            5 => Step::Execute(heartbeat(&lease)),
            6 => Step::Execute(Command::BeginStep {
                lease: lease.clone(),
                position: 1,
                name: "pay".into(),
                once: false,
                input: None,
                sleep_seconds: None,
                sleep_until: None,
                timeout_seconds: None,
            }),
            7 => Step::Execute(Command::CompleteStep {
                lease: lease.clone(),
                position: 1,
                output: Some(b"1".to_vec()),
            }),
            8 => Step::Execute(Command::Complete {
                lease: lease.clone(),
                steps: 1,
                output: None,
            }),
            9 => Step::Execute(claim_for(10)),
            10 | 25 => Step::Execute(Command::Release {
                lease: lease.clone(),
            }),
            22 | 29 | 36 => Step::Execute(start("charge")),
            23 | 26 | 30 | 37 => Step::Execute(claim_for(10)),
            31 | 35 => Step::Execute(Command::FailRun {
                lease: lease.clone(),
                failed_step: None,
                code: None,
                message: Some("body failure".into()),
                final_failure: Some(i == 35),
                retry_after_seconds: Some(2),
            }),
            32 => {
                clock.step(2_000);
                Step::Execute(claim_for(10))
            }
            34 | 39 => Step::Execute(Command::FailStep {
                lease: lease.clone(),
                position: 1,
                code: None,
                message: "step failure".into(),
                final_failure: true,
                retry_after_seconds: None,
            }),
            24 | 27 | 28 | 33 | 38 => Step::Execute(Command::BeginStep {
                lease: lease.clone(),
                position: 1,
                name: if i == 28 { "other" } else { "email" }.into(),
                once: true,
                input: None,
                sleep_seconds: None,
                sleep_until: None,
                timeout_seconds: None,
            }),
            40 => Step::Execute(Command::FailRun {
                lease: lease.clone(),
                failed_step: Some(1),
                code: None,
                message: None,
                final_failure: None,
                retry_after_seconds: None,
            }),
            42 => Step::Execute(Command::Fork {
                run_id: runs[0].clone(),
                from_step: 2,
                code: None,
                idempotency_key: None,
            }),
            41 => Step::Execute(start_with("charge", Some(b"{}"), Some("k-1"))),
            43 => Step::Execute(Command::Relabel {
                run: runs.last().unwrap().clone(),
                code: "v2".into(),
                if_unheld: false,
            }),
            44 => Step::Execute(claim_for(10)),
            45 => Step::Execute(Command::BeginStep {
                lease: lease.clone(),
                position: 1,
                name: "nap".into(),
                once: false,
                input: None,
                sleep_seconds: Some(60),
                sleep_until: None,
                timeout_seconds: None,
            }),
            46 => {
                let ironflowx_execution::Command::PutFunction(d) = put("charge", "v1", &[]) else {
                    unreachable!()
                };
                Step::Execute(ironflowx_execution::Command::PutFunction(
                    ironflowx_execution::Definition {
                        run_timeout_seconds: Some(60),
                        ..d
                    },
                ))
            }
            47 => Step::Execute(start("charge")),
            49 => {
                let ironflowx_execution::Command::PutFunction(d) = put("charge", "v1", &[]) else {
                    unreachable!()
                };
                Step::Execute(ironflowx_execution::Command::PutFunction(
                    ironflowx_execution::Definition {
                        step_timeout_seconds: Some(30),
                        ..d
                    },
                ))
            }
            50 => Step::Execute(claim_for(10)),
            51 | 52 => Step::Execute(Command::BeginStep {
                lease: lease.clone(),
                position: u32::try_from(i - 50).unwrap(),
                name: if i == 51 { "nap" } else { "pay" }.into(),
                once: false,
                input: None,
                sleep_seconds: (i == 51).then_some(60),
                sleep_until: None,
                timeout_seconds: (i == 52).then_some(5),
            }),
            53 => {
                clock.step(10_000);
                Step::Execute(Command::Fire {
                    limit: ironflowx_execution::FireLimit::MAX,
                })
            }
            48 => {
                clock.step(60_000);
                Step::Execute(Command::Fire {
                    limit: ironflowx_execution::FireLimit::MAX,
                })
            }
            _ => {
                if i > 11 {
                    clock.step(10_000);
                }
                Step::Execute(claim_for(10))
            }
        };
        let decided = match &step {
            Step::Emit(name) => {
                emit(&ledger, named(name)).await.unwrap();
                None
            }
            Step::Execute(cmd) => {
                let preview = {
                    let conn = ledger.store.lock().unwrap();
                    let opened = ironflowx_core::SequencedTime::from_event_clock(
                        Timestamp::from_millis(opened),
                    );
                    let at = ironflowx_core::SequencedTime::from_event_clock(
                        ironflowx_core::Clock::now(&clock),
                    );
                    let draws = Draws {
                        run_ids: &mut std::iter::repeat_with(|| {
                            uuid::Uuid::now_v7().to_string().parse().unwrap()
                        }),
                        retry_jitter: &mut std::iter::repeat(32_768),
                    };
                    let by = Emitter::from(embedder());
                    let decided =
                        ironflowx_execution::decide(&ReadStore(&conn), cmd, &by, at, opened, draws);
                    decided.unwrap_or_else(|e| panic!("step {i}: {e:?}"))
                };
                let (_, entries, _) = preview.into_parts();
                match execute(&ledger, cmd.clone()).await.unwrap() {
                    Answer::RunStarted { run, .. } => runs.push(run.to_string()),
                    Answer::Claimed(Some(c)) => {
                        lease = c.lease.to_string();
                        let run = c.lease.run.to_string();
                        if !runs.contains(&run) {
                            runs.push(run);
                        }
                    }
                    _ => {}
                }
                Some(entries.iter().map(entry_kind).collect::<Vec<_>>())
            }
        };
        let before = snapshot(&ledger).await;
        ledger.close().await;
        let (kinds, id) = last_record_kinds(dir.path());
        if let Some(decided) = decided {
            assert_eq!(
                kinds
                    .iter()
                    .filter(|k| **k != 0)
                    .copied()
                    .collect::<Vec<_>>(),
                decided,
                "step {i}"
            );
        }
        held.push(kinds.clone());
        let log = log_bytes(dir.path());
        let db = dir.path().join("read.db");
        let mut reads = Vec::new();
        for open_ in ["keeps", "rebuilds"] {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE IF NOT EXISTS sentinel (x)")
                .unwrap();
            if open_ == "rebuilds" {
                // Another record's ID at the same position: a diverged copy's store.
                let other = uuid::Uuid::now_v7().to_string();
                conn.execute("UPDATE meta SET record_id = ?1", [other])
                    .unwrap();
            }
            drop(conn);
            let opened = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
            let (last, kept) = {
                let conn = opened.store.lock().unwrap();
                let sentinel = "SELECT count(*) FROM sqlite_master WHERE name = 'sentinel'";
                let kept: u64 = conn.query_row(sentinel, [], |r| r.get(0)).unwrap();
                (crate::store::last_record(&conn).unwrap(), kept)
            };
            assert_eq!(last, Some(id.to_string()), "step {i}, {open_}");
            assert_eq!(kept, u64::from(open_ == "keeps"), "step {i}, {open_}");
            reads.push(snapshot(&opened).await);
            opened.close().await;
        }
        assert_eq!(reads, [before.clone(), before], "step {i}");
        assert_eq!(
            log_bytes(dir.path()),
            log,
            "step {i}: a restart appends nothing"
        );
        ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
        opened = ironflowx_core::Clock::now(&clock).as_millis();
    }
    let failed = ledger.get_run(&runs[1]).await.unwrap();
    assert_eq!(failed.status, ironflowx_execution::Status::Failed);
    ledger.close().await;
    for &(kind, step) in KINDS {
        let at = held.get(step).map(Vec::as_slice);
        assert!(
            at.is_some_and(|k| k.contains(&kind)),
            "kind {kind} at step {step}: {at:?}"
        );
    }
    let rows: BTreeSet<u8> = KINDS.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(rows.len(), KINDS.len(), "each kind has one row");
    let stored: BTreeSet<u8> = held.iter().flatten().copied().collect();
    assert_eq!(stored, rows, "every kind stored has its row");
}

/// RUN-18, the claim's order among equals: after an open, two 10 s leases are due alike, at the
/// open's time plus 10 s, and the first created is taken first, though its deadline, renewed a
/// second later, is the later one.
#[tokio::test]
async fn after_an_open_leases_due_alike_are_taken_in_creation_order() {
    use ironflowx_execution::Command;
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let first = started(&ledger, "charge").await;
    let second = started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 10).await.expect("the first run");
    assert_eq!(lease.run, first);
    claimed_lease(&ledger, 10).await.expect("the second run");
    clock.step(1_000);
    let heartbeat = Command::Heartbeat {
        leases: vec![lease.to_string()],
    };
    execute(&ledger, heartbeat).await.unwrap();
    ledger.close().await;
    clock.step(HOUR);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    clock.step(10_000);
    let taken = claimed_lease(&ledger, 10).await.expect("both are due");
    assert_eq!(taken.run, first, "the first created");
    let taken = claimed_lease(&ledger, 10).await.expect("the other");
    assert_eq!(taken.run, second);
    ledger.close().await;
}

/// RUN-18 at the end of time: an open a millisecond before the last timestamp protects a lease
/// until the last one, the sum saturating as a deadline does; the waiting read and the claim
/// agree, and neither fails.
#[tokio::test]
async fn an_open_at_the_last_timestamps_protects_a_lease_until_the_last() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    claimed_lease(&ledger, 10).await.expect("a due run");
    ledger.close().await;
    clock.step(i64::MAX - 1 - T);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let waiting = ledger.claimable(&claim_for(10), &clock).await.unwrap();
    assert_eq!(waiting, Some(Duration::from_millis(1)));
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    clock.step(1);
    let waiting = ledger.claimable(&claim_for(10), &clock).await.unwrap();
    assert_eq!(waiting, Some(Duration::ZERO));
    let taken = claimed_lease(&ledger, 10)
        .await
        .expect("the last timestamp is reached");
    assert_eq!(taken.run, run);
    ledger.close().await;
}

/// RUN-18 with D7: an open behind its last record, the clock set back, takes the last record's
/// time as its own, so a lease taken before that record is protected until that time plus its
/// length, by the clock.
#[tokio::test]
async fn an_open_behind_its_last_record_protects_from_that_records_time() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    claimed_lease(&ledger, 10).await.expect("a due run");
    clock.step(HOUR);
    emit(&ledger, named("later")).await.unwrap();
    ledger.close().await;
    clock.step(-HOUR);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(
        claimed_lease(&ledger, 10).await,
        None,
        "the lease's deadline passed long ago"
    );
    let waiting = ledger.claimable(&claim_for(10), &clock).await.unwrap();
    assert_eq!(waiting, Some(Duration::from_millis(3_610_000)));
    clock.step(HOUR + 9_999);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    clock.step(1);
    let taken = claimed_lease(&ledger, 10)
        .await
        .expect("the protection ended");
    assert_eq!(taken.run, run);
    ledger.close().await;
}

/// The waiting claim's query reads through its indexes too, for one pair and for two: per pair,
/// an indexed MIN of queued due times, an indexed MIN of the deadlines at least the longest lease
/// past the open, and only the deadlines before that read one by one; no table scan.
#[test]
fn the_waiting_claims_query_scans_no_table() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open_blocking(dir.path(), new_env_ref(), clock()).unwrap();
    let conn = ledger.store.lock().unwrap();
    for pairs in [1, 2] {
        let sql = crate::store::earliest_due_sql(pairs);
        let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let mut values: Vec<rusqlite::types::Value> = vec![T.into(), (T + 900_000).into()];
        values.extend((0..pairs * 2).map(|i| format!("p{i}").into()));
        let steps: Vec<String> = plan
            .query_map(rusqlite::params_from_iter(values), |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let steps = steps.join("; ");
        assert!(!steps.contains("SCAN runs"), "{steps}");
        let of = "(function=? AND code=? AND status=?";
        for search in [
            format!("COVERING INDEX runs_due {of})"),
            format!("COVERING INDEX runs_lapse {of} AND lease_until>?)"),
            format!("INDEX runs_lapse {of} AND lease_until<?)"),
        ] {
            let search = format!("SEARCH runs USING {search}");
            assert_eq!(steps.matches(&search).count(), pairs, "{search}: {steps}");
        }
    }
    drop(conn);
    drop(ledger);
}

/// A list reads through the index of its most selective filters (an event ID; else a function,
/// with its status if one is set; else a code label, with its status if one is set; else a
/// status), and the sequence's own index with none, each newest first with no sort of its own:
/// with a status beside another filter, SQLite would otherwise read through `runs_by_status`, all
/// of a status most runs share (Fable, review round 1), and a function's runs of a rare status are
/// found through both (Astra, review round 2).
#[test]
fn a_list_of_runs_reads_through_its_most_selective_index() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = Ledger::open_blocking(dir.path(), new_env_ref(), clock()).unwrap();
    let conn = ledger.store.lock().unwrap();
    for bits in 0..32u8 {
        let (function, status, event, before, code) = (
            bits & 1 != 0,
            bits & 2 != 0,
            bits & 4 != 0,
            bits & 8 != 0,
            bits & 16 != 0,
        );
        let sql = crate::store::runs_sql(function, code, status, event, before);
        let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let values: Vec<rusqlite::types::Value> =
            (0..plan.parameter_count()).map(|_| 1i64.into()).collect();
        let steps: Vec<String> = plan
            .query_map(rusqlite::params_from_iter(values), |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let (index, columns): (_, &[&str]) = match (event, function, code, status) {
            (true, ..) => ("runs_by_event", &["event_id"]),
            (false, true, _, true) => ("runs_by_function_status", &["function", "status"]),
            (false, true, _, false) => ("runs_by_function", &["function"]),
            (false, false, true, true) => ("runs_by_code_status", &["code", "status"]),
            (false, false, true, false) => ("runs_by_code", &["code"]),
            (false, false, false, true) => ("runs_by_status", &["status"]),
            (false, false, false, false) => ("sqlite_autoindex_runs_2", &[]),
        };
        let mut terms: Vec<String> = columns.iter().map(|c| format!("{c}=?")).collect();
        if before {
            terms.push("sequence<?".into());
        }
        let read = if terms.is_empty() {
            format!("SCAN runs USING INDEX {index}")
        } else {
            format!("SEARCH runs USING INDEX {index} ({})", terms.join(" AND "))
        };
        assert_eq!(steps, [read], "{sql}");
    }
    drop(conn);
    drop(ledger);
}

/// A failed run is listed with its error's code, and nothing of its message, before and after a
/// rebuilt read store (Astra, review round 1).
#[tokio::test]
async fn a_failed_run_is_listed_with_its_error_code_across_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    claimed_lease(&ledger, 10).await.expect("a due run");
    // Ten lost leases in a row: the tenth claim fails the run, and takes nothing.
    for lost in 1..=10 {
        clock.step(10_000);
        let taken = claimed_lease(&ledger, 10).await;
        assert_eq!(taken.is_some(), lost < 10, "claim {lost}");
    }
    let failed = run_filter(None, Some(crate::Status::Failed), None);
    let listed = ledger.list_runs(failed.clone(), None, None).await.unwrap();
    let shown: Vec<_> = listed
        .runs
        .iter()
        .map(|r| {
            (
                r.id,
                r.status,
                r.error.as_ref().map(|e| (e.code.as_deref(), &e.step)),
            )
        })
        .collect();
    let expected = [(
        run,
        crate::Status::Failed,
        Some((Some("ironflowx.executor_lost"), &None)),
    )];
    assert_eq!(shown, expected);
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let rebuilt = ledger.list_runs(failed, None, None).await.unwrap();
    assert_eq!(rebuilt, listed, "rebuilt alike");
    ledger.close().await;
}

/// D102 at the writer: a start whose record is appended but not yet folded holds back a repeat of
/// its key, which the writer decides only after the fold, so the repeat answers the first run and
/// appends nothing, never a second run. The fold is released only once the repeat waits in the
/// writer's queue while the first start's record is still unfolded and the writer waits in the
/// hold, so a repeat that comes late, or a writer that is only late, cannot pass it (Astra,
/// post-round-2 checks). Each wait has a
/// deadline, so an ordering that blocks fails rather than hangs.
#[tokio::test]
async fn a_repeated_key_waits_for_the_first_starts_fold() {
    use ironflowx_execution::Outcome as Answer;
    const BOUND: Duration = Duration::from_secs(10);
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    // A read waits for the put's fold, so the hold below is the first start's.
    ledger.get_function("charge").await.unwrap();
    ledger.hold_fold();
    let keyed = start_with("charge", None, Some("k-1"));
    let first = tokio::time::timeout(BOUND, execute(&ledger, keyed.clone()));
    let Answer::RunStarted {
        run,
        duplicate: false,
    } = first.await.expect("the first start answers").unwrap()
    else {
        panic!("a first run");
    };
    // The writer is in the hold, not only late (Astra, check of cd84aad).
    let deadline = tokio::time::Instant::now() + BOUND;
    while !ledger.fold_waiting() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the writer waits on the held fold within 10 s"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(ledger.unfolded(), "the first start's fold is held");
    let first = Answer::RunStarted {
        run,
        duplicate: true,
    };
    {
        let again = execute(&ledger, keyed);
        tokio::pin!(again);
        // The repeat is sent, and waits in the queue behind the held fold.
        let deadline = tokio::time::Instant::now() + BOUND;
        while ledger.queued() == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the repeat reaches the queue within 10 s"
            );
            tokio::select! {
                biased;
                early = &mut again => panic!("the repeat answered before the fold: {early:?}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
        // All at once: the repeat queued, the first start not yet folded, the writer in the hold.
        let state = (ledger.queued(), ledger.unfolded(), ledger.fold_waiting());
        assert_eq!(state, (1, true, true));
        ledger.release_fold();
        assert!(!ledger.fold_waiting(), "a release leaves no wait recorded");
        let again = tokio::time::timeout(BOUND, again);
        assert_eq!(again.await.expect("the repeat answers").unwrap(), first);
    }
    let all = ledger
        .list_runs(crate::RunFilter::default(), None, None)
        .await
        .unwrap();
    assert_eq!(run_ids(&all), [run]);
    ledger.close().await;
}

/// A run failed by a step asked for under another name is listed with its error's code and the
/// step it names, before and after a rebuilt read store (Fable, post-round-2 check).
#[tokio::test]
async fn a_failure_at_a_step_is_listed_with_its_step_across_a_rebuild() {
    use ironflowx_execution::{Command, StepRef};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 60)
        .await
        .expect("a due run")
        .to_string();
    let begin = |name: &str| Command::BeginStep {
        lease: lease.clone(),
        position: 1,
        name: name.into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin("pay")).await.unwrap();
    let complete = Command::CompleteStep {
        lease: lease.clone(),
        position: 1,
        output: Some(b"1".to_vec()),
    };
    execute(&ledger, complete).await.unwrap();
    execute(&ledger, begin("other")).await.unwrap();
    let failed = run_filter(None, Some(crate::Status::Failed), None);
    let listed = ledger.list_runs(failed.clone(), None, None).await.unwrap();
    let expected = crate::ListedError {
        code: Some("ironflowx.step_order".into()),
        step: Some(StepRef {
            position: 1,
            name: "pay".into(),
        }),
    };
    assert_eq!(run_ids(&listed), [run]);
    assert_eq!(listed.runs[0].error, Some(expected));
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    let rebuilt = ledger.list_runs(failed, None, None).await.unwrap();
    assert_eq!(rebuilt, listed, "rebuilt alike");
    ledger.close().await;
}

/// D7: the absolute retry time uses the writer's monotonic event time. Moving its clock back
/// delays the retry until that due time is reached, across a reopen as well.
#[tokio::test]
async fn a_clock_set_back_delays_retries_until_their_committed_due_time() {
    use ironflowx_execution::{Command, Outcome as Answer};

    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    ledger.get_run(&run.to_string()).await.unwrap();
    let lease = claimed_lease(&ledger, 10).await.unwrap().to_string();
    clock.step(HOUR);
    let failed = Command::FailRun {
        lease,
        failed_step: None,
        code: None,
        message: Some("later".into()),
        final_failure: None,
        retry_after_seconds: Some(5),
    };
    let due_at = Timestamp::from_millis(T + HOUR + 5_000);
    assert_eq!(
        execute(&ledger, failed).await.unwrap(),
        Answer::Retried { due_at }
    );
    let queued = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!(queued.due_at, Some(due_at));
    ledger.close().await;

    clock.step(-HOUR);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(ledger.get_run(&run.to_string()).await.unwrap(), queued);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    clock.step(HOUR);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    clock.step(4_999);
    assert_eq!(claimed_lease(&ledger, 10).await, None);
    clock.step(1);
    let taken = claimed_lease(&ledger, 10).await.unwrap();
    assert_eq!((taken.run, taken.execution), (run, 2));
    ledger.close().await;
}

#[tokio::test]
async fn the_log_keeps_each_report_with_its_error_time_and_execution() {
    use ironflowx_execution::{Command, Entry, Outcome as Answer, RunError, StepRef};

    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    let id = run.to_string();
    ledger.get_run(&id).await.unwrap();

    let mut expected = Vec::new();
    for (execution, code, message) in [
        (1, Some("timeout"), "the payment provider timed out"),
        (2, None, "the provider could not be reached"),
        (3, Some("busy"), "the provider is busy"),
        (4, Some("rejected"), "the payment was refused"),
    ] {
        let lease = claimed_lease(&ledger, 10).await.unwrap();
        assert_eq!((lease.run, lease.execution), (run, execution));
        let claim_time = ironflowx_core::Clock::now(&clock);
        clock.step(10);
        let at = Timestamp::from_millis(claim_time.as_millis() + 10);
        let due_at = Timestamp::from_millis(at.as_millis() + 10_000);
        let step = (execution != 3).then(|| StepRef {
            position: 1,
            name: "pay".into(),
        });
        let error = RunError {
            code: code.map(str::to_owned),
            message: message.into(),
            step: step.clone(),
        };
        let cmd = match step {
            Some(step) => {
                let begin = Command::BeginStep {
                    lease: lease.to_string(),
                    position: step.position,
                    name: step.name,
                    once: false,
                    input: None,
                    sleep_seconds: None,
                    sleep_until: None,
                    timeout_seconds: None,
                };
                let attempt = if execution == 4 { 3 } else { execution };
                assert_eq!(
                    execute(&ledger, begin).await.unwrap(),
                    Answer::StepBegun(ironflowx_execution::Begun::Run {
                        attempt,
                        timeout_at: None
                    })
                );
                Command::FailStep {
                    lease: lease.to_string(),
                    position: 1,
                    code: error.code.clone(),
                    message: message.into(),
                    final_failure: execution == 4,
                    retry_after_seconds: Some(10),
                }
            }
            None => Command::FailRun {
                lease: lease.to_string(),
                failed_step: None,
                code: error.code.clone(),
                message: Some(message.into()),
                final_failure: None,
                retry_after_seconds: Some(10),
            },
        };
        let outcome = execute(&ledger, cmd).await.unwrap();
        let entry = if execution == 4 {
            assert_eq!(
                outcome,
                Answer::StepFailed {
                    error: error.clone()
                }
            );
            Entry::StepFailed {
                run,
                position: 1,
                error,
            }
        } else {
            assert_eq!(outcome, Answer::Retried { due_at });
            Entry::RetryScheduled { run, error, due_at }
        };
        expected.push((execution, claim_time, at, entry));
        let read = ledger.get_run(&id).await.unwrap();
        assert_eq!(read.body_failures, u32::from(execution >= 3));
        clock.step(10_000);
    }
    let release = Command::Release {
        lease: format!("{id}.4"),
    };
    execute(&ledger, release).await.unwrap();
    ledger.get_run(&id).await.unwrap();
    let lease = claimed_lease(&ledger, 10).await.unwrap();
    let terminal_claim_at = ironflowx_core::Clock::now(&clock);
    assert_eq!((lease.run, lease.execution), (run, 5));
    clock.step(25);
    let terminal_at = Timestamp::from_millis(terminal_claim_at.as_millis() + 25);
    let code = "terminal";
    let message = "payment could not finish";
    let terminal = Command::FailRun {
        lease: lease.to_string(),
        failed_step: None,
        code: Some(code.into()),
        message: Some(message.into()),
        final_failure: Some(true),
        retry_after_seconds: None,
    };
    assert_eq!(
        execute(&ledger, terminal).await.unwrap(),
        Answer::RunEnded(ironflowx_execution::RunEnd {
            run,
            status: ironflowx_execution::Status::Failed,
            error: Some(RunError {
                code: Some(code.into()),
                message: message.into(),
                step: None
            }),
        }),
    );
    let read = ledger.get_run(&id).await.unwrap();
    assert_eq!(
        (read.execution, read.ended_at, read.body_failures),
        (5, Some(terminal_at), 2)
    );
    ledger.close().await;
    let (records, _) = log_records(dir.path());
    let mut records = records.into_iter().filter_map(|record| match record {
        record::Decoded::Entries { entries, .. } => Some(entries),
        record::Decoded::Genesis { .. } => None,
    });
    for (execution, claim_time, failed_at, failure) in expected {
        let lease_until = Timestamp::from_millis(claim_time.as_millis() + 10_000);
        let claim = Entry::Claimed {
            run,
            execution,
            lease_until,
        };
        let taking = records
            .find(|r| r.execution.iter().any(|e| *e == claim))
            .expect("the claim");
        assert_eq!(taking.record.time, claim_time);
        let failed = records
            .find(|r| r.execution.iter().any(|e| *e == failure))
            .expect("the failure");
        assert_eq!(failed.record.time, failed_at, "execution {execution}");
        assert!(
            failed.record.events.is_empty(),
            "only a run's end emits an event"
        );
    }
    let taking = records.next().expect("the release");
    assert_eq!(taking.execution, [Entry::Released { run }]);
    let taking = records.next().expect("the fifth claim");
    assert_eq!(taking.record.time, terminal_claim_at);
    assert_eq!(
        taking.execution,
        [Entry::Claimed {
            run,
            execution: 5,
            lease_until: Timestamp::from_millis(terminal_claim_at.as_millis() + 10_000),
        }],
    );
    let terminal = records.next().expect("the terminal failure");
    assert!(records.next().is_none(), "the terminal record is last");
    assert_eq!(terminal.record.time, terminal_at);
    let [count, failure] = terminal.execution.as_slice() else {
        panic!("a count and a run failure: {terminal:?}");
    };
    assert_eq!(*count, Entry::TerminalFailureReported { run, body: true });
    let mut written = Vec::new();
    ironflowx_execution::encode(failure, &mut written);
    // Kind 10 followed by its run ID, code and message, each a length-prefixed string.
    let mut expected = vec![10];
    for field in [&*id, code, message] {
        expected.extend_from_slice(&u32::try_from(field.len()).unwrap().to_le_bytes());
        expected.extend_from_slice(field.as_bytes());
    }
    assert_eq!(written, expected);
    let [event] = terminal.record.events.as_slice() else {
        panic!("one end event: {terminal:?}");
    };
    let data = format!(
        r#"{{"run_id":"{run}","function":"charge","code":"v1","error":{{"code":"{code}","message":"{message}"}}}}"#
    );
    assert_eq!(
        (event.name.as_str(), event.data.as_slice()),
        ("ironflowx.run.failed", data.as_bytes())
    );
}

/// A code without its message, or an error's step position without its name or not a number.
#[tokio::test]
async fn a_malformed_error_is_a_store_failure() {
    for set in [
        "error_code = 'missing_message'",
        "error_message = 'm', error_step_position = 1",
        "error_message = 'm', error_step_position = 'x', error_step_name = 'pay'",
    ] {
        malformed_error_fails_reads(set).await;
    }
}

async fn malformed_error_fails_reads(set: &str) {
    use ironflowx_execution::{Command, ExecutionView as _};

    let dir = tempfile::tempdir().unwrap();
    let ledger = open(dir.path(), new_env_ref()).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    ledger.get_run(&run.to_string()).await.unwrap();
    let lease = claimed_lease(&ledger, 60).await.unwrap();
    execute(
        &ledger,
        Command::BeginStep {
            lease: lease.to_string(),
            position: 1,
            name: "pay".into(),
            once: false,
            input: None,
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        },
    )
    .await
    .unwrap();
    ledger.get_run(&run.to_string()).await.unwrap();
    {
        let conn = ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        assert_eq!(view.run(run).unwrap().unwrap().error, None);
        assert_eq!(view.step(run, 1).unwrap().error, None);
        conn.execute_batch(&format!("UPDATE runs SET {set}; UPDATE steps SET {set};"))
            .unwrap();
        assert!(view.run(run).is_err(), "{set}");
        assert!(view.step(run, 1).is_err(), "{set}");
    }
    ledger.close().await;
}

/// A step failure's step reference reads back from a store of the schema before `steps` kept it,
/// which is rebuilt rather than read without it.
#[tokio::test]
async fn a_step_failure_survives_a_store_without_its_step_reference() {
    use ironflowx_execution::{Command, ExecutionView as _, StepRef};

    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 60).await.unwrap().to_string();
    let begin = Command::BeginStep {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin).await.unwrap();
    let fail = Command::FailStep {
        lease,
        position: 1,
        code: None,
        message: "declined".into(),
        final_failure: true,
        retry_after_seconds: None,
    };
    execute(&ledger, fail).await.unwrap();
    // The writer acknowledges before folding. Wait for this failure before inspecting its row.
    ledger.get_run(&run.to_string()).await.unwrap();
    let step = |ledger: &Ledger| {
        let conn = ledger.store.lock().unwrap();
        ReadStore(&conn).step(run, 1).unwrap().error.unwrap().step
    };
    let named = Some(StepRef {
        position: 1,
        name: "pay".into(),
    });
    // A read first: it waits for every acknowledged record to be folded, which the store's own
    // connection, read by `step`, does not.
    ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!(step(&ledger), named);
    ledger.close().await;
    rusqlite::Connection::open(dir.path().join("read.db"))
        .unwrap()
        .execute_batch("ALTER TABLE steps DROP COLUMN error_step_name")
        .unwrap();
    let ledger = open(dir.path(), env).await;
    assert_eq!(step(&ledger), named);
    ledger.close().await;
}

#[tokio::test]
async fn a_reported_retry_resets_lost_leases() {
    use ironflowx_execution::{Command, Outcome as Answer};
    for step in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let clock = clock();
        let env = new_env_ref();
        let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
        execute(&ledger, put("charge", "v1", &[])).await.unwrap();
        let run = started(&ledger, "charge").await;
        let id = run.to_string();
        ledger.get_run(&id).await.unwrap();
        for execution in 1..=10 {
            let lease = claimed_lease(&ledger, 10).await.unwrap();
            assert_eq!((lease.run, lease.execution), (run, execution));
            if execution < 10 {
                clock.step(10_000);
            }
        }
        assert_eq!(ledger.get_run(&id).await.unwrap().lost_leases, 9);
        let lease = format!("{id}.10");
        let report = if step {
            execute(
                &ledger,
                Command::BeginStep {
                    lease: lease.clone(),
                    position: 1,
                    name: "pay".into(),
                    once: false,
                    input: None,
                    sleep_seconds: None,
                    sleep_until: None,
                    timeout_seconds: None,
                },
            )
            .await
            .unwrap();
            Command::FailStep {
                lease,
                position: 1,
                code: None,
                message: "later".into(),
                final_failure: false,
                retry_after_seconds: Some(2),
            }
        } else {
            Command::FailRun {
                lease,
                failed_step: None,
                code: None,
                message: Some("later".into()),
                final_failure: None,
                retry_after_seconds: Some(2),
            }
        };
        let due_at = Timestamp::from_millis(T + 92_000);
        assert_eq!(
            execute(&ledger, report).await.unwrap(),
            Answer::Retried { due_at }
        );
        let queued = ledger.get_run(&id).await.unwrap();
        assert_eq!(queued.lost_leases, 0, "step report: {step}");
        ledger.close().await;
        std::fs::remove_file(dir.path().join("read.db")).unwrap();
        let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
        assert_eq!(ledger.get_run(&id).await.unwrap(), queued);
        clock.step(2_000);
        assert_eq!(claimed_lease(&ledger, 10).await.unwrap().execution, 11);
        clock.step(10_000);
        assert_eq!(claimed_lease(&ledger, 10).await.unwrap().execution, 12);
        assert_eq!(ledger.get_run(&id).await.unwrap().lost_leases, 1);
        ledger.close().await;
    }
}

/// A run that has an error lists one whatever its code: a codeless failure outside any step lists
/// an error of neither code nor step, `{}` on the wire, and a codeless step failure keeps its step;
/// a run with no error lists none. The same after a rebuilt read store (#225's handoff).
#[tokio::test]
async fn a_codeless_failure_is_listed_as_an_error_across_a_rebuild() {
    use ironflowx_execution::{Command, StepRef};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let ledger = open(dir.path(), env).await;
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    // Outside any step: a final body failure without a code.
    let body = started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 60).await.unwrap().to_string();
    let fail = Command::FailRun {
        lease,
        failed_step: None,
        code: None,
        message: Some("it broke".into()),
        final_failure: Some(true),
        retry_after_seconds: None,
    };
    execute(&ledger, fail).await.unwrap();
    // At step 1: a final step failure without a code, which the run's failure names.
    let step = started(&ledger, "charge").await;
    let lease = claimed_lease(&ledger, 60).await.unwrap().to_string();
    let begin = Command::BeginStep {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin).await.unwrap();
    let fail_step = Command::FailStep {
        lease: lease.clone(),
        position: 1,
        code: None,
        message: "declined".into(),
        final_failure: true,
        retry_after_seconds: None,
    };
    execute(&ledger, fail_step).await.unwrap();
    let fail = Command::FailRun {
        lease,
        failed_step: Some(1),
        code: None,
        message: None,
        final_failure: None,
        retry_after_seconds: None,
    };
    execute(&ledger, fail).await.unwrap();
    let clean = started(&ledger, "charge").await;
    let expected = [
        (clean, None),
        (
            step,
            Some(crate::ListedError {
                code: None,
                step: Some(StepRef {
                    position: 1,
                    name: "pay".into(),
                }),
            }),
        ),
        (
            body,
            Some(crate::ListedError {
                code: None,
                step: None,
            }),
        ),
    ];
    let all = ledger
        .list_runs(crate::RunFilter::default(), None, None)
        .await
        .unwrap();
    let shown: Vec<_> = all.runs.iter().map(|r| (r.id, r.error.clone())).collect();
    assert_eq!(shown, expected);
    assert_eq!(all.runs[2].body_failures, 1);
    ledger.close().await;
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = open(dir.path(), env).await;
    let rebuilt = ledger
        .list_runs(crate::RunFilter::default(), None, None)
        .await
        .unwrap();
    assert_eq!(rebuilt, all, "rebuilt alike");
    ledger.close().await;
}

/// TMR-5 at the committed head, and OPR-4 on the read store: a sleeping run holds no lease, so no
/// claim takes it before its due time, and explain agrees with a claim a millisecond before it
/// and at it; the execution that claims it then completes the sleep once, and a second begin of
/// the completed sleep appends nothing. A read store rebuilt from the log reads it the same.
#[tokio::test]
async fn a_sleep_holds_no_lease_and_completes_once_at_the_committed_head() {
    use crate::Reason;
    use ironflowx_core::Clock;
    use ironflowx_execution::{Begun, Command, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    execute(&ledger, put("charge", "v1", &[])).await.unwrap();
    let run = started(&ledger, "charge").await;
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, Some(run));
    let nap = |execution: u32, sleep_seconds| Command::BeginStep {
        lease: format!("{run}.{execution}"),
        position: 1,
        name: "nap".into(),
        once: false,
        input: None,
        sleep_seconds,
        sleep_until: None,
        timeout_seconds: None,
    };
    let due = Timestamp::from_millis(T + 60_000);
    assert_eq!(
        execute(&ledger, nap(1, Some(60))).await.unwrap(),
        Answer::StepBegun(Begun::Sleeping { due_at: due })
    );
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!(
        (read.status, read.due_at, read.lease_until, read.lost_leases),
        (ironflowx_execution::Status::Queued, Some(due), None, 0)
    );
    ledger.close().await;
    // The sleep is one record: the step's begin and its companion.
    let (records, _) = log_records(dir.path());
    let Some(record::Decoded::Entries { entries, .. }) = records.last() else {
        panic!("a record of entries");
    };
    let kinds: Vec<u8> = entries
        .execution
        .iter()
        .map(|e| {
            let mut bytes = Vec::new();
            ironflowx_execution::encode(e, &mut bytes);
            bytes[0]
        })
        .collect();
    assert_eq!(kinds, [4, 26]);
    std::fs::remove_file(dir.path().join("read.db")).unwrap();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(
        ledger.get_run(&run.to_string()).await.unwrap(),
        read,
        "rebuilt"
    );
    clock.step(due.as_millis() - clock.now().as_millis() - 1);
    let (before, _) = ledger.explain(&run.to_string()).await.unwrap();
    assert!(
        matches!(before.reason, Reason::Sleeping { due_at, .. } if due_at == due),
        "{before:?}"
    );
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, None);
    clock.step(1);
    let (at, _) = ledger.explain(&run.to_string()).await.unwrap();
    assert!(
        matches!(at.reason, Reason::WaitingForClaim { since, .. } if since == due),
        "{at:?}"
    );
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, Some(run));
    let null = Answer::StepBegun(Begun::Completed {
        output: b"null".to_vec(),
    });
    assert_eq!(execute(&ledger, nap(2, None)).await.unwrap(), null);
    ledger.close().await;
    let (_, completed) = log_records(dir.path());
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(execute(&ledger, nap(2, Some(60))).await.unwrap(), null);
    ledger.close().await;
    assert_eq!(
        log_records(dir.path()).1,
        completed,
        "a second begin of the completed sleep appends nothing"
    );
}

/// `next_deadline` leaves out a step whose run's own deadline has passed, as fire does: once the
/// run's deadline passes, the earliest left is the run's, not its step's earlier one. It reads at
/// the ledger's event time, never behind its last record, and a failed read of the steps fails it.
#[tokio::test]
async fn next_deadline_leaves_out_a_step_behind_its_runs_deadline() {
    use ironflowx_execution::{Command, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), new_env_ref(), clock.clone())
        .await
        .unwrap();
    let Command::PutFunction(def) = put("charge", "v1", &[]) else {
        unreachable!()
    };
    let timed = ironflowx_execution::Definition {
        run_timeout_seconds: Some(30),
        step_timeout_seconds: Some(10),
        ..def
    };
    execute(&ledger, Command::PutFunction(timed)).await.unwrap();
    let run = started(&ledger, "charge").await;
    let claim = Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    let Answer::Claimed(Some(_)) = execute(&ledger, claim).await.unwrap() else {
        panic!("a claim");
    };
    let begin = Command::BeginStep {
        lease: format!("{run}.1"),
        position: 1,
        name: "pay".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin).await.unwrap();
    let (step, own) = (T + 10_000, T + 30_000);
    assert_eq!(
        ledger.next_deadline().await.map(|(next, _)| next),
        Ok(Some(Timestamp::from_millis(step))),
        "the step's, first"
    );
    clock.step(30_000);
    assert_eq!(
        ledger.next_deadline().await.map(|(next, _)| next),
        Ok(Some(Timestamp::from_millis(own))),
        "at the run's deadline, the run's alone"
    );
    // A clock set back behind the last record reads at the record's time, as fire does.
    execute(&ledger, put("other", "v1", &[])).await.unwrap();
    clock.set(Timestamp::from_millis(T + 5_000));
    assert_eq!(
        ledger.next_deadline().await.map(|(next, _)| next),
        Ok(Some(Timestamp::from_millis(own))),
        "a clock behind the last record, the run's alone"
    );
    assert_eq!(
        ledger.next_deadline().await.map(|(_, at)| at),
        Ok(Timestamp::from_millis(T + 30_000)),
        "read at the last record's time"
    );
    // A step read that fails fails the answer, rather than leaving the step out.
    let db = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    db.execute_batch("DROP TABLE steps").unwrap();
    drop(db);
    assert_eq!(
        ledger.next_deadline().await.map(|(next, _)| next),
        Err(ReadError::Unavailable)
    );
}

/// A run timeout that ends a run with a timed step open clears the step's stored deadline in the
/// live store, which `steps_by_deadline` then leaves out (the index membership is checked by
/// `the_step_deadline_index_holds_only_open_timed_steps`), and `next_deadline` names none; a
/// rebuild of `read.db` from the log folds the same rows.
#[tokio::test]
async fn an_ended_runs_open_step_leaves_no_deadline_live_or_rebuilt() {
    use ironflowx_execution::{Command, FireLimit, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let Command::PutFunction(def) = put("charge", "v1", &[]) else {
        unreachable!()
    };
    let timed = ironflowx_execution::Definition {
        run_timeout_seconds: Some(30),
        step_timeout_seconds: Some(60),
        ..def
    };
    execute(&ledger, Command::PutFunction(timed)).await.unwrap();
    let run = started(&ledger, "charge").await;
    let claim = Command::Claim {
        functions: vec!["charge@v1".into()],
        lease_seconds: Some(10),
        wait_seconds: None,
    };
    let Answer::Claimed(Some(_)) = execute(&ledger, claim).await.unwrap() else {
        panic!("a claim");
    };
    let begin = Command::BeginStep {
        lease: format!("{run}.1"),
        position: 1,
        name: "pay".into(),
        once: false,
        input: None,
        sleep_seconds: None,
        sleep_until: None,
        timeout_seconds: None,
    };
    execute(&ledger, begin).await.unwrap();
    // A read waits for the record's fold, which the raw rows below do not (the writer answers
    // first).
    ledger.get_run(&run.to_string()).await.unwrap();
    let open = (run.to_string(), 1, Some(T + 60_000));
    assert_eq!(step_rows(&ledger), [open], "timed");
    clock.step(30_000);
    let fire = Command::Fire {
        limit: FireLimit::MAX,
    };
    execute(&ledger, fire).await.unwrap();
    ledger.get_run(&run.to_string()).await.unwrap();
    let cleared = (run.to_string(), 1, None);
    assert_eq!(
        step_rows(&ledger),
        std::slice::from_ref(&cleared),
        "the run's end took it"
    );
    assert_eq!(ledger.next_deadline().await.map(|(next, _)| next), Ok(None));
    ledger.close().await;
    let db = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    let other = uuid::Uuid::now_v7().to_string();
    db.execute("UPDATE meta SET record_id = ?1", [other])
        .unwrap();
    db.execute_batch("CREATE TABLE sentinel (x)").unwrap();
    drop(db);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let kept: u64 = {
        let conn = ledger.store.lock().unwrap();
        let sentinel = "SELECT count(*) FROM sqlite_master WHERE name = 'sentinel'";
        conn.query_row(sentinel, [], |r| r.get(0)).unwrap()
    };
    assert_eq!(kept, 0, "a rebuild");
    assert_eq!(step_rows(&ledger), [cleared], "rebuilt from the log");
    ledger.close().await;
}

/// TMR-3 at the committed head: a timeout is a lower bound. A `Complete` the ledger accepts after
/// the run's deadline and before any fire counts, and the fire then finds nothing due and appends
/// nothing. The deadline is the run's creation time plus the run timeout, written beside the
/// creation in one record, and `next_deadline` names it until the run ends.
#[tokio::test]
async fn a_completion_before_the_fire_counts_at_the_committed_head() {
    use ironflowx_execution::{Command, FireLimit, Outcome as Answer, RunEnd, Status};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let Command::PutFunction(def) = put("charge", "v1", &[]) else {
        unreachable!()
    };
    let timed = ironflowx_execution::Definition {
        run_timeout_seconds: Some(30),
        ..def
    };
    execute(&ledger, Command::PutFunction(timed)).await.unwrap();
    let run = started(&ledger, "charge").await;
    let deadline = Timestamp::from_millis(T + 30_000);
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!(read.deadline, Some(deadline));
    assert_eq!(
        ledger.next_deadline().await.map(|(next, _)| next),
        Ok(Some(deadline))
    );
    assert_eq!(claim_of(&ledger, &["charge@v1"]).await, Some(run));
    clock.step(30_001);
    let complete = Command::Complete {
        lease: format!("{run}.1"),
        steps: 0,
        output: None,
    };
    assert_eq!(
        execute(&ledger, complete).await.unwrap(),
        Answer::RunEnded(RunEnd {
            run,
            status: Status::Completed,
            error: None,
        })
    );
    assert_eq!(
        ledger.next_deadline().await.map(|(next, _)| next),
        Ok(None),
        "an ended run's is none"
    );
    ledger.close().await;
    let (records, head) = log_records(dir.path());
    let kinds = records.iter().find_map(|r| {
        let record::Decoded::Entries { entries, .. } = r else {
            return None;
        };
        let kinds: Vec<u8> = entries
            .execution
            .iter()
            .map(|e| {
                let mut bytes = Vec::new();
                ironflowx_execution::encode(e, &mut bytes);
                bytes[0]
            })
            .collect();
        kinds.contains(&24).then_some(kinds)
    });
    let kinds = kinds.expect("a record with the run's deadline");
    assert_eq!(kinds, [2, 24], "the creation and its deadline, one record");
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let fired = execute(
        &ledger,
        Command::Fire {
            limit: FireLimit::MAX,
        },
    )
    .await;
    assert_eq!(
        fired.unwrap(),
        Answer::Fired {
            fired: 0,
            next_due: None
        }
    );
    let read = ledger.get_run(&run.to_string()).await.unwrap();
    assert_eq!((read.status, read.error), (Status::Completed, None));
    ledger.close().await;
    assert_eq!(log_records(dir.path()).1, head, "the fire appends nothing");
}

/// After a reopen, two open steps whose stored order and effective order differ fire in effective
/// order, and `next_deadline` and `next_due` name the earlier effective one. "slow" has the
/// earlier stored deadline but a 300 s lease, which the open at `T + 20 s` protects until
/// `T + 320 s`; "quick" has the later one, `T + 40 s`, and a 10 s lease. A third step, a day
/// ahead, is past the cutoff of the open plus the longest lease, so it is read in stored order,
/// last. "quick" is on its last attempt, so its timeout is final; a rebuild of `read.db` from the
/// log then reads every run and step the same.
#[tokio::test]
async fn after_a_reopen_steps_fire_in_effective_order() {
    use ironflowx_execution::{Command, FireLimit, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let mut runs = Vec::new();
    for (name, timeout, lease, attempts) in [
        ("slow", 30, 300, None),
        ("quick", 40, 10, Some(1)),
        ("far", 86_400, 10, None),
    ] {
        let Command::PutFunction(def) = put(name, "v1", &[]) else {
            unreachable!()
        };
        let timed = ironflowx_execution::Definition {
            step_timeout_seconds: Some(timeout),
            max_attempts: attempts,
            ..def
        };
        execute(&ledger, Command::PutFunction(timed)).await.unwrap();
        let run = started(&ledger, name).await;
        let claim = Command::Claim {
            functions: vec![format!("{name}@v1")],
            lease_seconds: Some(lease),
            wait_seconds: None,
        };
        let Answer::Claimed(Some(_)) = execute(&ledger, claim).await.unwrap() else {
            panic!("a claim");
        };
        let begin = Command::BeginStep {
            lease: format!("{run}.1"),
            position: 1,
            name: "pay".into(),
            once: false,
            input: None,
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        };
        execute(&ledger, begin).await.unwrap();
        runs.push(run);
    }
    let [slow, quick, far] = runs.as_slice() else {
        unreachable!()
    };
    let at = |seconds: i64| Some(Timestamp::from_millis(T + seconds * 1_000));
    // Stored, "slow" is first.
    ledger.get_run(&far.to_string()).await.unwrap();
    let mut stored = step_rows(&ledger);
    stored.sort_by_key(|&(.., deadline)| deadline);
    let ids = [slow, quick, far].map(ToString::to_string);
    let millis = |seconds: i64| Some(T + seconds * 1_000);
    let expected = [(30, 0), (40, 1), (86_400, 2)].map(|(s, i)| (ids[i].clone(), 1, millis(s)));
    assert_eq!(stored, expected, "the stored order");
    ledger.close().await;
    clock.step(20_000);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    // The next deadline, and the event time the read judged it at.
    let read_at = |next: i64, now: i64| Ok((at(next), Timestamp::from_millis(T + now * 1_000)));
    assert_eq!(ledger.next_deadline().await, read_at(40, 20), "effective");
    let fire = || Command::Fire {
        limit: FireLimit::new(1).unwrap(),
    };
    clock.set(Timestamp::from_millis(T + 39_999));
    let nothing = Answer::Fired {
        fired: 0,
        next_due: at(40),
    };
    assert_eq!(execute(&ledger, fire()).await.unwrap(), nothing);
    clock.set(Timestamp::from_millis(T + 40_000));
    let fired = |next_due| Answer::Fired { fired: 1, next_due };
    assert_eq!(execute(&ledger, fire()).await.unwrap(), fired(at(320)));
    let read = ledger.get_run(&quick.to_string()).await.unwrap();
    assert_eq!(
        (read.status, read.timed_out, read.due_at, read.retry),
        (ironflowx_execution::Status::Queued, true, at(40), None),
        "quick timed out for good"
    );
    let open = ledger.get_run(&slow.to_string()).await.unwrap();
    assert!(!open.timed_out, "slow is still protected");
    assert_eq!(ledger.next_deadline().await, read_at(320, 40));
    clock.set(Timestamp::from_millis(T + 320_000));
    assert_eq!(execute(&ledger, fire()).await.unwrap(), fired(at(86_400)));
    let read = ledger.get_run(&slow.to_string()).await.unwrap();
    assert_eq!(
        (read.timed_out, read.retry),
        (true, Some(ironflowx_execution::RetryTarget::Step(1))),
        "slow retried step 1"
    );
    // The retry ended slow's execution, and with it its step's deadline (D178); the rebuild
    // below folds the same rows.
    let mut rows = step_rows(&ledger);
    rows.sort_by_key(|(id, ..)| ids.iter().position(|i| i == id));
    assert_eq!(
        rows,
        [
            (ids[0].clone(), 1, None),
            (ids[1].clone(), 1, millis(40)),
            (ids[2].clone(), 1, millis(86_400))
        ],
        "the step rows after both fires"
    );
    assert_eq!(ledger.next_deadline().await, read_at(86_400, 320));
    let read = ledger.get_run(&far.to_string()).await.unwrap();
    assert!(!read.timed_out, "far is a day ahead");
    let before = snapshot(&ledger).await;
    ledger.close().await;
    let db = rusqlite::Connection::open(dir.path().join("read.db")).unwrap();
    let other = uuid::Uuid::now_v7().to_string();
    db.execute("UPDATE meta SET record_id = ?1", [other])
        .unwrap();
    drop(db);
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(snapshot(&ledger).await, before, "rebuilt from the log");
    ledger.close().await;
}

/// D182: a store this version wrote is never reused by an earlier 0.6 build, and a store such a
/// build made or folded into is never reused by this one. The newest earlier writer's open is this
/// one's but for the name it probes the triggers' table by, `triggers`: `store::existing` under
/// that name is its decision, and discards this store. The emulated rollback leaves what an
/// earlier build's fold leaves: `triggers`, a final step timeout folded without its run's
/// `timed_out` mark (before #362), and the deadline of a released execution's open step kept
/// (#361, or a round trip through it). Opened again here, the store is rebuilt, and the timed-out
/// execution's release answers `Conflict` rather than `Released`.
#[tokio::test]
async fn a_store_an_earlier_0_6_build_reads_is_rebuilt_both_ways() {
    use ironflowx_execution::{Command, Entry, FireLimit, Outcome as Answer};
    let dir = tempfile::tempdir().unwrap();
    let env = new_env_ref();
    let clock = clock();
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let mut runs = Vec::new();
    for (name, attempts) in [("final", Some(1)), ("released", None)] {
        let Command::PutFunction(def) = put(name, "v1", &[]) else {
            unreachable!()
        };
        let timed = ironflowx_execution::Definition {
            step_timeout_seconds: Some(30),
            max_attempts: attempts,
            ..def
        };
        execute(&ledger, Command::PutFunction(timed)).await.unwrap();
        let run = started(&ledger, name).await;
        let claim = Command::Claim {
            functions: vec![format!("{name}@v1")],
            lease_seconds: Some(10),
            wait_seconds: None,
        };
        let Answer::Claimed(Some(_)) = execute(&ledger, claim).await.unwrap() else {
            panic!("a claim");
        };
        let begin = Command::BeginStep {
            lease: format!("{run}.1"),
            position: 1,
            name: "pay".into(),
            once: false,
            input: None,
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        };
        execute(&ledger, begin).await.unwrap();
        runs.push(run);
    }
    let [timed_out, released] = runs.as_slice() else {
        unreachable!()
    };
    let release = |run| Command::Release {
        lease: format!("{run}.1"),
    };
    execute(&ledger, release(released)).await.unwrap();
    clock.step(30_000);
    let fire = Command::Fire {
        limit: FireLimit::MAX,
    };
    let fired = Answer::Fired {
        fired: 1,
        next_due: None,
    };
    assert_eq!(execute(&ledger, fire).await.unwrap(), fired);
    let read = ledger.get_run(&timed_out.to_string()).await.unwrap();
    assert!(read.timed_out, "{read:?}");
    ledger.close().await;
    // A final timeout, the step's outcome and a release, not a retry, which sets the mark too.
    let (records, head) = log_records(dir.path());
    let Some(record::Decoded::Entries { entries, .. }) = records.last() else {
        panic!("the fire's record");
    };
    let path = dir.path().join("read.db");
    let error = ironflowx_execution::RunError {
        code: Some("ironflowx.step_timed_out".into()),
        message: format!(
            "step 1 \"pay\" passed its deadline, {} ms after the epoch",
            T + 30_000
        ),
        step: Some(ironflowx_execution::StepRef {
            position: 1,
            name: "pay".into(),
        }),
    };
    let expected = [
        Entry::StepFailed {
            run: *timed_out,
            position: 1,
            error,
        },
        Entry::Released { run: *timed_out },
    ];
    // The whole record: no event, as only a run's end writes one.
    let events = ironflowx_events::Record {
        time: Timestamp::from_millis(T + 30_000),
        events: Vec::new(),
    };
    assert_eq!(entries.record, events);
    assert!(
        entries.execution.len() == 2
            && entries.execution.iter().zip(&expected).all(|(s, e)| s == e),
        "{:?}",
        entries.execution
    );
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE sentinel (x)")
        .unwrap();
    let kept = |triggers| crate::store::existing(&path, env, head, triggers).is_some();
    assert!(!kept("triggers"), "the newest earlier writer discards it");
    assert!(kept(crate::store::TRIGGERS), "this version keeps it");
    let sentinel = |ledger: &Ledger| -> u64 {
        let conn = ledger.store.lock().unwrap();
        let sql = "SELECT count(*) FROM sqlite_master WHERE name = 'sentinel'";
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    };
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    let before = snapshot(&ledger).await;
    assert_eq!(sentinel(&ledger), 1, "this version reuses its own store");
    let open_step = (released.to_string(), 1, None);
    assert!(before.4.contains(&open_step), "{:?}", before.4);
    ledger.close().await;
    let stale = || -> Option<i64> {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let sql = "SELECT deadline FROM steps WHERE run_id = ?1";
        conn.query_row(sql, [released.to_string()], |r| r.get(0))
            .unwrap()
    };
    // What an earlier build's fold leaves, with or without its table's name.
    let folded_earlier = |rename: &str| {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(rename).unwrap();
        let marks = conn.execute(
            "UPDATE runs SET timed_out = 0 WHERE id = ?1",
            [timed_out.to_string()],
        );
        assert_eq!(marks.unwrap(), 1);
        let kept = conn.execute(
            "UPDATE steps SET deadline = ?1 WHERE run_id = ?2",
            rusqlite::params![T + 30_000, released.to_string()],
        );
        assert_eq!(kept.unwrap(), 1);
        drop(conn);
        assert_eq!(stale(), Some(T + 30_000));
    };
    // The hazard the rename fences: the records alone do not show an earlier build's fold, so a
    // store that kept this version's table names is reused, the mark lost and the deadline kept.
    folded_earlier("");
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(sentinel(&ledger), 1, "reused without the rename");
    let read = ledger.get_run(&timed_out.to_string()).await.unwrap();
    assert!(!read.timed_out, "the mark an earlier build's fold left out");
    ledger.close().await;
    assert_eq!(stale(), Some(T + 30_000), "the deadline it kept");
    folded_earlier("ALTER TABLE function_triggers RENAME TO triggers");
    let ledger = Ledger::open(dir.path(), env, clock.clone()).await.unwrap();
    assert_eq!(sentinel(&ledger), 0, "a rebuild");
    assert_eq!(snapshot(&ledger).await, before, "rebuilt from the log");
    let refused = execute(&ledger, release(timed_out)).await;
    let Err(SubmitError::Refused(r)) = refused else {
        panic!("{refused:?}");
    };
    let conflict = (ErrorKind::Conflict, "this execution timed out");
    assert_eq!((r.kind(), r.message()), conflict);
    ledger.close().await;
}
