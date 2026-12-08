//! Run the shared contract on SQL, with the same transaction boundary as a fold.

use super::*;

struct SqlTables(Connection);

impl SqlTables {
    fn empty() -> Self {
        Self::scanning(true)
    }

    /// Reversed, a missing ordering shows even where the planner would produce it; forward, an
    /// ordering the reverse scan happens to give shows too.
    fn scanning(reversed: bool) -> Self {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.pragma_update(None, "reverse_unordered_selects", reversed)
            .unwrap();
        Self(conn)
    }
}

macro_rules! setters {
    ($(fn $method:ident($($arg:ident: $ty:ty),*);)*) => {
        $(fn $method(&mut self, $($arg: $ty),*) -> rusqlite::Result<()> {
            let tx = self.0.transaction()?;
            Tables(&tx).$method($($arg),*)?;
            tx.commit()
        })*
    };
}

impl ExecutionTables for SqlTables {
    type Error = rusqlite::Error;

    setters! {
        fn put_function(f: &Function);
        fn create_fork(fork: &ironflowx_execution::RunForked, time: Timestamp, by: &Emitter);
        fn carry_step(run: RunId, position: u32, origin: RunId);
        fn create_run(run: &Run);
        fn claim(run: RunId, execution: u32, lease_until: Timestamp, lease_seconds: u32, by: &Emitter);
        fn renew(run: RunId, lease_until: Timestamp);
        fn lose_lease(run: RunId, lost_leases: u32);
        fn release(run: RunId, at: Timestamp);
        fn sleep(run: RunId, position: u32, due_at: Timestamp);
        fn begin_step(run: RunId, step: &Step);
        fn complete_step(run: RunId, position: u32, output: &[u8]);
        fn fail_step(run: RunId, position: u32, error: &RunError, counts: bool);
        fn retry(run: RunId, error: &RunError, due_at: Timestamp, target: RetryTarget);
        fn terminal_failure_reported(run: RunId, body: bool);
        fn complete_run(run: RunId, output: &[u8], at: Timestamp);
        fn fail_run(run: RunId, error: &RunError, at: Timestamp);
        fn start_key(key: &str, run: RunId);
        fn relabel(run: RunId, code: &str, ended: Option<Timestamp>);
        fn set_run_timeout(function: &str, seconds: u32);
        fn set_deadline(run: RunId, deadline: Timestamp);
        fn set_step_timeout(function: &str, seconds: u32);
        fn set_step_deadline(run: RunId, position: u32, deadline: Timestamp);
        fn time_out(run: RunId);
        fn journal(run: RunId, at: Timestamp, by: &Emitter, entry: &Recorded);
    }
}

macro_rules! reads {
    ($(fn $method:ident($($arg:ident: $ty:ty),*) -> $result:ty;)*) => {
        $(fn $method(&self, $($arg: $ty),*) -> Result<$result, StoreError> {
            ReadStore(&self.0).$method($($arg),*)
        })*
    };
}

impl ExecutionView for SqlTables {
    type Error = StoreError;

    reads! {
        fn function(name: &str) -> Option<Function>;
        fn triggered_by(event: &str, other_than: &str) -> u64;
        fn function_count() -> u64;
        fn functions_after(after: Option<&str>, limit: u32) -> Vec<Function>;
        fn run(id: RunId) -> Option<Run>;
        fn started(key: &str) -> Option<(RunId, String)>;
        fn runs_before(function: Option<&str>, code: Option<&str>, status: Option<Status>, event: Option<EventId>, before: Option<u64>, limit: u32) -> Vec<RunSummary>;
        fn step(run: RunId, position: u32) -> Step;
        fn triggered(event: &str) -> Vec<ironflowx_execution::Triggered>;
        fn run_event(id: EventId) -> Event;
        fn last_run_sequence() -> u64;
        fn claimable(pairs: &[(String, String)], now: Timestamp, opened: Timestamp, skip: u32) -> Option<Run>;
        fn recorded_origin(run: RunId, position: u32) -> Option<RunId>;
        fn journal_rows(run: RunId, position: Option<u32>, after: u32, budget: &mut PageBudget) -> Vec<JournalRow>;
        fn journal_before(run: RunId, through: u32, positions: &[u32]) -> JournalBefore;
        fn held(function: &str, code: &str, now: Timestamp, opened: Timestamp) -> u64;
        fn queued_because(run: RunId) -> QueuedBecause;
        fn journal_length(run: RunId) -> u32;
        fn deadlines(limit: u32) -> Vec<(RunId, Timestamp)>;
        fn step_deadlines(now: Timestamp, opened: Timestamp, limit: u32) -> Vec<(RunId, u32, Timestamp)>;
    }
}

#[test]
fn sql_tables_follow_the_contract() {
    ironflowx_execution::contract::run(|| SqlTables::scanning(true));
    ironflowx_execution::contract::run(|| SqlTables::scanning(false));
}

fn emitter() -> Emitter {
    "key:0190b5f0-0000-7000-8000-000000000001".parse().unwrap()
}

fn run_id(sequence: u32) -> RunId {
    format!("0190b5f0-0000-7000-8000-{sequence:012}")
        .parse()
        .unwrap()
}

fn queued(t: &mut SqlTables, sequence: u32, function: &str, due: i64) -> RunId {
    use ironflowx_execution::{Entry, fold};

    let run = run_id(sequence);
    let created = Entry::RunCreated {
        run,
        sequence: sequence.into(),
        function: function.into(),
        code: "v1".into(),
        origin: Origin::Input(b"null".to_vec()),
    };
    fold(
        t,
        &[created.into()],
        Timestamp::from_millis(due),
        &emitter(),
    )
    .unwrap();
    run
}

/// A damaged row before a page fails the read of what the page takes from it: a claim's
/// execution, or a failure's code.
#[test]
fn sql_a_damaged_row_before_a_page_fails_it() {
    let mut t = SqlTables::empty();
    let (run, _) = begin_first_step(&mut t);
    let at = Timestamp::from_millis(200);
    let by = emitter();
    let claimed = Recorded::Claimed {
        execution: 1,
        lease_until: Timestamp::from_millis(10_100),
        lost_leases: None,
    };
    t.journal(run, at, &by, &claimed).unwrap();
    let failed = Recorded::StepFailed {
        position: 1,
        error: RunError {
            code: Some("declined".into()),
            message: "no".into(),
            step: None,
        },
        due_at: Some(at),
    };
    t.journal(run, at, &by, &failed).unwrap();
    let before = t.journal_before(run, 3, &[1]).unwrap();
    assert_eq!(
        (before.execution, before.step_failures),
        (1, vec![(1, Some("declined".into()), 1)])
    );
    for damage in [
        "UPDATE journal SET execution = 'x' WHERE kind = 'claimed'",
        "UPDATE journal SET execution = NULL WHERE kind = 'claimed'",
        "UPDATE journal SET error_code = X'FF' WHERE kind = 'step_failed'",
    ] {
        t.0.execute_batch("SAVEPOINT damage").unwrap();
        t.0.execute_batch(damage).unwrap();
        assert!(t.journal_before(run, 3, &[1]).is_err(), "{damage}");
        t.0.execute_batch("ROLLBACK TO damage; RELEASE damage")
            .unwrap();
    }
}

/// The read asks a page's budget by lengths alone, before it reads a row: of each kind's
/// input, output or error, in bytes, and nothing of a kind with none.
#[test]
fn sql_a_journal_rows_size_is_its_payload_in_bytes() {
    let mut t = SqlTables::empty();
    let (run, step) = begin_first_step(&mut t);
    let at = Timestamp::from_millis(200);
    let by = emitter();
    let error = RunError {
        code: Some("é".into()),
        message: "ü 1".into(),
        step: None,
    };
    let claimed = Recorded::Claimed {
        execution: 1,
        lease_until: Timestamp::from_millis(10_100),
        lost_leases: None,
    };
    t.journal(run, at, &by, &claimed).unwrap();
    let second = Step {
        position: 2,
        input: Some("ünput".into()),
        ..step.clone()
    };
    t.begin_step(run, &second).unwrap();
    t.journal(
        run,
        at,
        &by,
        &Recorded::StepBegan {
            position: 2,
            deadline: None,
        },
    )
    .unwrap();
    t.complete_step(run, 2, b"output").unwrap();
    t.journal(run, at, &by, &Recorded::StepCompleted { position: 2 })
        .unwrap();
    t.fail_step(run, 1, &error, true).unwrap();
    let failed = Recorded::StepFailed {
        position: 1,
        error: error.clone(),
        due_at: None,
    };
    t.journal(run, at, &by, &failed).unwrap();
    let body = Recorded::BodyFailed {
        error: error.clone(),
        due_at: at,
    };
    t.journal(run, at, &by, &body).unwrap();
    t.journal(run, at, &by, &Recorded::Released).unwrap();
    t.complete_run(run, b"the run's output", at).unwrap();
    t.journal(run, at, &by, &Recorded::Completed).unwrap();
    let ended = Recorded::Failed {
        error,
        lost_leases: None,
    };
    t.journal(run, at, &by, &ended).unwrap();
    let mut sizes = t.0.prepare(JOURNAL_SIZES).unwrap();
    let rows = sizes.query_map(params![run.to_string(), 0, None::<u32>], |r| {
        Ok((r.get::<_, u32>(0)?, r.get::<_, usize>(2)?))
    });
    let sizes: Vec<_> = rows.unwrap().map(Result::unwrap).collect();
    // created's "null"; claimed; the begin's 6 bytes in 5 characters; the output; each failure's
    // 6 bytes in 4 characters; released; the run's output; the run's failure.
    let expected = [4, 0, 6, 6, 6, 6, 0, 16, 6];
    assert_eq!(sizes, (1..).zip(expected).collect::<Vec<_>>());
}

fn begin_first_step(t: &mut SqlTables) -> (RunId, Step) {
    let run = queued(t, 1, "charge", 100);
    t.claim(run, 1, Timestamp::from_millis(10_100), 10, &emitter())
        .unwrap();
    let step = Step {
        position: 1,
        name: "reserve".into(),
        once: false,
        input: None,
        execution: 1,
        failures: 0,
        output: None,
        error: None,
        sleep_until: None,
        deadline: None,
    };
    t.begin_step(run, &step).unwrap();
    (run, step)
}

#[test]
fn step_and_run_failure_should_match_without_a_step_reference() {
    let mut t = SqlTables::empty();
    let (run, step) = begin_first_step(&mut t);
    let failure = RunError {
        code: Some("worker.error".into()),
        message: "reserve failed".into(),
        step: None,
    };
    t.fail_step(run, step.position, &failure, true).unwrap();
    let recorded = t.run(run).unwrap().unwrap().error;
    assert_eq!(recorded, Some(failure));
    assert_eq!(t.step(run, step.position).unwrap().error, recorded);
}

#[test]
fn rebegin_refuses_a_missing_counted_step() {
    let mut t = SqlTables::empty();
    let (run, step) = begin_first_step(&mut t);
    t.0.execute("DELETE FROM steps WHERE run_id = ?1", [run.to_string()])
        .unwrap();
    let before = t.run(run).unwrap().unwrap();
    assert_eq!(before.steps, 1);
    assert!(matches!(
        t.step(run, 1),
        Err(StoreError(rusqlite::Error::QueryReturnedNoRows))
    ));
    let replacement = Step {
        name: "another-step".into(),
        execution: 2,
        ..step
    };
    assert!(
        matches!(
            t.begin_step(run, &replacement),
            Err(rusqlite::Error::QueryReturnedNoRows)
        ),
        "begin repaired a missing step"
    );
    assert_eq!(t.run(run).unwrap().unwrap(), before);
    assert!(matches!(
        t.step(run, 1),
        Err(StoreError(rusqlite::Error::QueryReturnedNoRows))
    ));
}

/// Waiting claims read the same due ranges without a `now` cap.
#[test]
fn sql_waiting_due_is_the_earliest_of_matching_pairs() {
    let mut t = SqlTables::empty();
    let base = 1_000_000;
    let refund = queued(&mut t, 1, "refund", base + 500);
    queued(&mut t, 2, "charge", base + 2_000);
    let charge = queued(&mut t, 3, "charge", base + 1_000);
    let charge_v1 = ("charge".into(), "v1".into());
    let charge_v2 = ("charge".into(), "v2".into());
    let refund_v1 = ("refund".into(), "v1".into());
    let charges = std::slice::from_ref(&charge_v1);
    let refunds = std::slice::from_ref(&refund_v1);
    let both = [charge_v1.clone(), refund_v1.clone()];
    let due = |t: &SqlTables, pairs: &[_], opened| {
        ReadStore(&t.0)
            .earliest_due(pairs, Timestamp::from_millis(opened))
            .unwrap()
            .map(Timestamp::as_millis)
    };

    assert_eq!(due(&t, &[], 0), None, "no waiting claim pairs");
    assert_eq!(
        due(&t, charges, 0),
        Some(base + 1_000),
        "earliest queued time for the pair"
    );
    assert_eq!(
        due(&t, std::slice::from_ref(&charge_v2), 0),
        None,
        "unmatched code"
    );
    assert_eq!(
        due(&t, &[charge_v2, refund_v1.clone()], 0),
        Some(base + 500),
        "unknown pairs have no due time"
    );
    assert_eq!(
        due(&t, &both, 0),
        Some(base + 500),
        "earliest due across both pairs"
    );

    t.claim(
        charge,
        1,
        Timestamp::from_millis(base + 700),
        10,
        &emitter(),
    )
    .unwrap();
    t.claim(
        refund,
        1,
        Timestamp::from_millis(base + 400),
        10,
        &emitter(),
    )
    .unwrap();
    assert_eq!(
        due(&t, charges, 0),
        Some(base + 700),
        "lease deadline beats a later queued run"
    );
    assert_eq!(
        due(&t, refunds, 0),
        Some(base + 400),
        "lease deadline when the open is earlier"
    );
    assert_eq!(
        due(&t, charges, base + 100),
        Some(base + 2_000),
        "a queued run can beat a protected lease"
    );
    assert_eq!(
        due(&t, refunds, base + 100),
        Some(base + 10_100),
        "protected lease is due at open plus length"
    );

    let cutoff = base + 700 - longest_lease();
    assert_eq!(
        due(&t, charges, cutoff),
        Some(base + 700),
        "deadline at the cutoff"
    );
    assert_eq!(
        due(&t, charges, cutoff + 1),
        Some(base + 700),
        "deadline just below the cutoff"
    );
    assert_eq!(
        due(&t, refunds, cutoff),
        Some(base + 400),
        "deadline below the cutoff"
    );

    // Probe the status predicates with ended rows that still hold both timestamps.
    let mut ended = t.run(refund).unwrap().unwrap();
    t.complete_run(refund, b"null", Timestamp::from_millis(base + 300))
        .unwrap();
    for (sequence, status) in [(4, Status::Completed), (5, Status::Failed)] {
        ended.id = run_id(sequence);
        ended.sequence = sequence.into();
        ended.status = status;
        ended.due_at = Some(Timestamp::from_millis(base + 200));
        t.create_run(&ended).unwrap();
    }
    assert_eq!(
        due(&t, refunds, 0),
        None,
        "ended runs are never due in the indexed range"
    );
    assert_eq!(
        due(&t, refunds, base + 100),
        None,
        "ended runs are never due in the protected range"
    );
}

/// A refused entry rolls back even changes made by earlier entries in its record.
#[test]
fn sql_a_refused_record_leaves_the_fold_unchanged() {
    use ironflowx_execution::Entry;

    let mut t = SqlTables::empty();
    let previous = Uuid::from_u128(1);
    t.0.execute(
        "INSERT INTO meta VALUES (1, 'env', 'token', ?1, ?2, 1)",
        params![FORMAT, previous.to_string()],
    )
    .unwrap();
    let (run, step) = begin_first_step(&mut t);
    let before = t.run(run).unwrap();
    let time = Timestamp::from_millis(200);
    let entries = Entries {
        record: ironflowx_events::Record {
            time,
            events: vec![],
        },
        execution: vec![
            Entry::LeaseRenewed {
                run,
                lease_until: Timestamp::from_millis(10_200),
            }
            .into(),
            Entry::StepCompleted {
                run,
                position: 2,
                output: b"1".to_vec(),
            }
            .into(),
        ],
    };

    let record = (Uuid::from_u128(2), &entries, &emitter());
    let result = apply(&mut t.0, 1, Some(record), false);
    assert!(
        matches!(result, Err(rusqlite::Error::QueryReturnedNoRows)),
        "record with a missing step is refused ({result:?})"
    );
    assert_eq!(
        applied(&t.0).unwrap(),
        1,
        "refused record preserves the applied position"
    );
    assert_eq!(
        last_record(&t.0).unwrap(),
        Some(previous.to_string()),
        "refused record preserves the last record ID"
    );
    assert_eq!(
        t.run(run).unwrap(),
        before,
        "refused record rolled back the preceding renewal"
    );
    assert_eq!(
        t.step(run, 1).unwrap(),
        step,
        "refused record preserves the open step"
    );
}

/// Every write of a fork belongs to the same fold. Refusing any one leaves neither half-journal
/// nor a fork row. The caller receives SQLite's error for the write that failed.
#[test]
fn a_fork_fold_is_atomic_at_each_setter() {
    use ironflowx_execution::{Entry, ForkSource, OriginRange, RunForked, fold};
    for (table, guard) in [
        ("runs", "1"),
        ("journal", "NEW.kind='fork_to'"),
        ("journal", "NEW.kind='fork_from'"),
        ("carried_step_origins", "1"),
        ("journal_related", "1"),
        ("journal", "NEW.kind='carried'"),
    ] {
        let mut tables = SqlTables::empty();
        let (source, _) = begin_first_step(&mut tables);
        tables.complete_step(source, 1, b"[ 7 ]").unwrap();
        let before = journal_all(&tables, source);
        let fork = run_id(2);
        let entry = Entry::RunForked(RunForked {
            run: fork,
            sequence: 2,
            function: "charge".into(),
            code: "v2".into(),
            source: ForkSource {
                run_id: source,
                step: 2,
            },
            origins: vec![OriginRange {
                through: 1,
                origin: source,
            }],
        });
        tables.0.execute_batch(&format!("CREATE TRIGGER refuse BEFORE INSERT ON {table} WHEN {guard} BEGIN SELECT RAISE(ABORT,'refused fork write'); END")).unwrap();
        let tx = tables.0.transaction().unwrap();
        let result = fold(
            &mut Tables(&tx),
            &[entry.into()],
            Timestamp::from_millis(42),
            &emitter(),
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            "refused fork write",
            "{table} {guard}"
        );
        tx.rollback().unwrap();
        assert_eq!(tables.run(fork).unwrap(), None);
        assert_eq!(journal_all(&tables, source), before);
    }
}

/// Each way an execution ends takes its open step out of `steps_by_deadline`, so no read passes
/// over it (D178): the index's entries, read through it, counted before and after each end. A
/// relabel that ends none and a renewal leave the entry. With the clear refused, each end that
/// clears is refused with SQLite's error, and changes nothing.
#[test]
fn each_execution_end_leaves_no_step_deadline_entry() {
    let entries = |t: &SqlTables| -> i64 {
        t.0.query_row(
            "SELECT COUNT(*) FROM steps INDEXED BY steps_by_deadline WHERE deadline IS NOT NULL
             AND output IS NULL AND error_message IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    for (end, left) in [
        ("release", 0),
        ("step retry", 0),
        ("body retry", 0),
        ("relabel that ends it", 0),
        ("claim", 0),
        ("failure", 0),
        ("relabel that ends none", 1),
        ("renewal", 1),
    ] {
        for refused in [false, true] {
            let mut t = SqlTables::empty();
            let (run, step) = begin_first_step(&mut t);
            t.set_step_deadline(run, 1, Timestamp::from_millis(5_000))
                .unwrap();
            assert_eq!(entries(&t), 1, "{end}: before");
            if refused {
                t.0.execute_batch("CREATE TRIGGER refuse BEFORE UPDATE OF deadline ON steps BEGIN SELECT RAISE(ABORT,'refused clear'); END").unwrap();
            }
            let before = t.run(run).unwrap();
            let error = RunError {
                code: None,
                message: "declined".into(),
                step: None,
            };
            let later = Timestamp::from_millis(20_000);
            let result = match end {
                "release" => t.release(run, later),
                "step retry" => t.retry(run, &error, later, RetryTarget::Step(step.position)),
                "body retry" => t.retry(run, &error, later, RetryTarget::Body),
                "relabel that ends it" => t.relabel(run, "v2", Some(later)),
                "claim" => t.claim(run, 2, later, 10, &emitter()),
                "failure" => t.fail_run(run, &error, later),
                "relabel that ends none" => t.relabel(run, "v2", None),
                _ => t.renew(run, later),
            };
            if refused && left == 0 {
                assert_eq!(result.unwrap_err().to_string(), "refused clear", "{end}");
                assert_eq!(
                    (entries(&t), t.run(run).unwrap()),
                    (1, before),
                    "{end}: refused"
                );
            } else {
                result.unwrap();
                assert_eq!(entries(&t), left, "{end}: after");
            }
        }
    }
}

/// A final step timeout folds as its step failure, the release and the timeout mark, all or none:
/// refusing the mark, the last write, fails the fold with SQLite's error, and the run reads as it
/// did, so a late call of the execution is not answered as if it still held the run (review
/// round 1 of #362). Without the refusal, the same fold marks the run.
#[test]
fn a_final_step_timeout_folds_its_mark_or_nothing() {
    use ironflowx_execution::{Entry, fold};
    for refused in [true, false] {
        let mut tables = SqlTables::empty();
        let (run, _) = begin_first_step(&mut tables);
        let before = tables.run(run).unwrap();
        if refused {
            tables.0.execute_batch("CREATE TRIGGER refuse BEFORE UPDATE OF timed_out ON runs WHEN NEW.timed_out = 1 BEGIN SELECT RAISE(ABORT,'refused timeout mark'); END").unwrap();
        }
        let error = RunError {
            code: Some("ironflowx.step_timed_out".into()),
            message: "step 1 timed out".into(),
            step: None,
        };
        let entries = [
            Entry::StepFailed {
                run,
                position: 1,
                error,
            }
            .into(),
            Entry::Released { run }.into(),
        ];
        let tx = tables.0.transaction().unwrap();
        let result = fold(
            &mut Tables(&tx),
            &entries,
            Timestamp::from_millis(42),
            &emitter(),
        );
        if refused {
            assert_eq!(result.unwrap_err().to_string(), "refused timeout mark");
            tx.rollback().unwrap();
            assert_eq!(tables.run(run).unwrap(), before);
        } else {
            result.unwrap();
            tx.commit().unwrap();
            let read = tables.run(run).unwrap().unwrap();
            assert_eq!(
                (read.status, read.timed_out),
                (ironflowx_execution::Status::Queued, true)
            );
        }
    }
}

#[test]
fn a_journal_insert_from_before_the_relabel_never_reaches_this_store() {
    let mut tables = SqlTables::empty();
    let run = queued(&mut tables, 1, "charge", 42);
    // A writer from before the relabel supplies its 16 columns positionally: this table has more.
    let old = tables.0.execute(
        "INSERT INTO journal VALUES (?1, 2, 42, ?2, 'created', 'charge', 'v1',
         NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
        params![run.to_string(), emitter().to_string()],
    );
    assert!(old.is_err(), "{old:?}");
    // So it never gets the chance: its open probes `idempotency`, finds none, and rebuilds (D153).
    let probe = tables
        .0
        .prepare("SELECT key, event_id FROM idempotency LIMIT 0");
    assert!(probe.is_err());
}

#[test]
fn fork_reads_refuse_damaged_links_and_outcomes() {
    use ironflowx_execution::{Entry, ForkSource, OriginRange, RunForked, fold};
    let mut tables = SqlTables::empty();
    let (source, step) = begin_first_step(&mut tables);
    let error = RunError {
        code: Some("declined".into()),
        message: "declined".into(),
        step: Some(StepRef {
            position: 1,
            name: step.name.clone(),
        }),
    };
    tables.fail_step(source, 1, &error, true).unwrap();
    let fork = run_id(2);
    let entry = Entry::RunForked(RunForked {
        run: fork,
        sequence: 2,
        function: "charge".into(),
        code: "v2".into(),
        source: ForkSource {
            run_id: source,
            step: 2,
        },
        origins: vec![OriginRange {
            through: 1,
            origin: source,
        }],
    });
    fold(
        &mut tables,
        &[entry.into()],
        Timestamp::from_millis(42),
        &emitter(),
    )
    .unwrap();
    // An unrelated run really owns an outcome at the same position.
    let unrelated = queued(&mut tables, 3, "charge", 100);
    tables.begin_step(unrelated, &step).unwrap();
    tables.complete_step(unrelated, 1, b"3").unwrap();
    tables.0.execute_batch("SAVEPOINT wrong_origin").unwrap();
    tables
        .0
        .execute(
            "UPDATE carried_step_origins SET origin=?1",
            [unrelated.to_string()],
        )
        .unwrap();
    assert!(
        tables.step(fork, 1).is_err(),
        "execution accepted the wrong origin"
    );
    assert!(
        tables.recorded_origin(fork, 1).is_err(),
        "wrong origin accepted before append"
    );
    tables
        .0
        .execute_batch("ROLLBACK TO wrong_origin; RELEASE wrong_origin")
        .unwrap();
    assert!(tables.recorded_origin(source, 2).is_err());
    for damage in [
        "UPDATE steps SET error_message=NULL, error_code=NULL, error_step_position=NULL,
             error_step_name=NULL, output=NULL",
        "UPDATE steps SET output=X'3432'",
        "UPDATE steps SET error_step_name=NULL",
        "UPDATE steps SET error_step_position=NULL",
        "UPDATE steps SET output=X'3432', error_message=NULL, error_code=NULL",
    ] {
        tables.0.execute_batch("SAVEPOINT outcome").unwrap();
        tables.0.execute_batch(damage).unwrap();
        assert!(
            tables.step(fork, 1).is_err(),
            "execution accepted damaged outcome: {damage}"
        );
        tables
            .0
            .execute_batch("ROLLBACK TO outcome; RELEASE outcome")
            .unwrap();
    }
    for (run, sql) in [
        (source, "UPDATE runs SET sequence='text' WHERE sequence=1"),
        (source, "UPDATE runs SET function=X'FF' WHERE sequence=1"),
        (source, "UPDATE journal SET code=NULL WHERE kind='created'"),
        (
            fork,
            "UPDATE journal SET position=NULL WHERE kind='fork_from'",
        ),
        (
            source,
            "UPDATE journal SET position=NULL WHERE kind='fork_to'",
        ),
        (fork, "UPDATE journal SET code=NULL WHERE kind='fork_from'"),
        (fork, "UPDATE runs SET function=X'FF' WHERE sequence=2"),
        (fork, "UPDATE runs SET sequence='text' WHERE sequence=2"),
        (
            fork,
            "UPDATE journal SET position=-1 WHERE kind='carried';
                UPDATE steps SET position=-1",
        ),
        (
            fork,
            "UPDATE journal_related SET related_run=run_id WHERE number=2",
        ),
        (fork, "UPDATE steps SET once='text'"),
        (fork, "UPDATE steps SET name=X'FF'"),
        (fork, "UPDATE steps SET input='text'"),
        (
            fork,
            "UPDATE journal_related SET related_run='bad' WHERE number=2",
        ),
        (
            fork,
            "UPDATE runs SET event_id='malformed' WHERE sequence=2",
        ),
        (
            fork,
            "UPDATE runs SET input='text', event_id='019a8f3c-7e21-7b4a-9c3d-000000000001'
            WHERE sequence=2",
        ),
        (fork, "UPDATE steps SET error_step_name=X'FF'"),
        (fork, "UPDATE steps SET error_code=X'FF'"),
        (fork, "UPDATE steps SET output='text'"),
        (fork, "UPDATE steps SET output=X'31'"),
        (
            fork,
            "UPDATE steps SET output=X'31', error_message=NULL, error_code='orphan'",
        ),
        (
            fork,
            "UPDATE steps SET error_code=NULL, error_message=NULL,
                                 error_step_position=NULL, error_step_name=NULL",
        ),
    ] {
        tables.0.execute_batch("SAVEPOINT damage").unwrap();
        tables.0.execute_batch(sql).unwrap();
        let token = "00000000000000000000000000000001".parse().unwrap();
        let read = ironflowx_execution::get_run_journal;
        assert!(
            read(&tables, token, &run.to_string(), None, None, None).is_err(),
            "{sql}"
        );
        tables
            .0
            .execute_batch("ROLLBACK TO damage; RELEASE damage")
            .unwrap();
    }
    for sql in [
        "UPDATE runs SET fork_source='bad' WHERE sequence=2",
        "UPDATE runs SET fork_step='bad' WHERE sequence=2",
    ] {
        tables.0.execute_batch("SAVEPOINT damage").unwrap();
        tables.0.execute_batch(sql).unwrap();
        assert!(tables.run(fork).is_err(), "{sql}");
        tables
            .0
            .execute_batch("ROLLBACK TO damage; RELEASE damage")
            .unwrap();
    }
    tables
        .0
        .execute_batch("UPDATE carried_step_origins SET origin='bad'")
        .unwrap();
    assert!(tables.recorded_origin(fork, 1).is_err());
}

/// Every journal row of `run`, a page budget of 200 entries at a time.
fn journal_all(tables: &SqlTables, run: RunId) -> Vec<JournalRow> {
    let mut budget = PageBudget::new(std::num::NonZeroU32::new(200));
    tables.journal_rows(run, None, 0, &mut budget).unwrap()
}

/// A sleep's two writes answer SQLite's own error and change nothing; its three reads, of the
/// journal's due time, the step's and the queue's reason, fail on a damaged time instead of
/// reading it as no sleep.
#[test]
fn a_sleep_answers_sqlite_errors_and_refuses_damaged_times() {
    let mut t = SqlTables::empty();
    let (run, step) = begin_first_step(&mut t);
    let due = Timestamp::from_millis(70_000);
    let before = t.run(run).unwrap();
    for table in ["runs", "steps"] {
        t.0.execute_batch(&format!("CREATE TRIGGER refuse BEFORE UPDATE ON {table} BEGIN SELECT RAISE(ABORT,'refused sleep write'); END")).unwrap();
        let refused = t.sleep(run, 1, due).unwrap_err();
        assert_eq!(refused.to_string(), "refused sleep write", "{table}");
        t.0.execute_batch("DROP TRIGGER refuse").unwrap();
        assert_eq!(t.run(run).unwrap(), before, "{table}: the run as it was");
        assert_eq!(t.step(run, 1).unwrap(), step, "{table}: the step as it was");
    }
    t.sleep(run, 1, due).unwrap();
    t.journal(
        run,
        Timestamp::from_millis(200),
        &emitter(),
        &Recorded::Slept { due_at: due },
    )
    .unwrap();
    assert_eq!(t.queued_because(run).unwrap(), QueuedBecause::Slept);
    let mut budget = PageBudget::new(std::num::NonZeroU32::new(200));
    t.0.execute_batch("SAVEPOINT damage").unwrap();
    t.0.execute_batch("UPDATE journal SET due_at = 'x' WHERE kind = 'released'")
        .unwrap();
    assert!(
        t.journal_rows(run, None, 0, &mut budget).is_err(),
        "the journal"
    );
    assert!(t.queued_because(run).is_err(), "the reason");
    t.0.execute_batch("ROLLBACK TO damage; UPDATE steps SET sleep_until = 'x'")
        .unwrap();
    assert!(t.step(run, 1).is_err(), "the step");
}

/// A run's end that cannot clear its open step's deadline answers SQLite's error and changes
/// nothing, rather than leave the step in fire's index behind an ended run.
#[test]
fn a_run_end_that_cannot_clear_its_steps_deadline_answers_the_error() {
    let mut t = SqlTables::empty();
    let (run, step) = begin_first_step(&mut t);
    t.set_step_deadline(run, 1, Timestamp::from_millis(30_000))
        .unwrap();
    let before = (t.run(run).unwrap(), t.step(run, 1).unwrap());
    t.0.execute_batch(
        "CREATE TRIGGER refuse BEFORE UPDATE OF deadline ON steps
         BEGIN SELECT RAISE(ABORT, 'refused deadline write'); END",
    )
    .unwrap();
    let error = RunError {
        code: None,
        message: "bug".into(),
        step: None,
    };
    let refused = t
        .fail_run(run, &error, Timestamp::from_millis(20_000))
        .unwrap_err();
    assert_eq!(refused.to_string(), "refused deadline write");
    let after = (t.run(run).unwrap(), t.step(run, 1).unwrap());
    assert_eq!(after, before, "the run and {step:?} as they were");
}

/// A put that cannot clear the triggers of the function it replaces answers SQLite's error and
/// changes nothing, rather than commit the new definition beside the old triggers.
#[test]
fn a_put_that_cannot_clear_its_old_triggers_answers_the_error() {
    let mut t = SqlTables::empty();
    let old = Function {
        definition: Definition {
            name: "charge".into(),
            code: "v1".into(),
            triggers: vec!["order.placed".into()],
            max_attempts: None,
            first_delay_seconds: None,
            max_delay_seconds: None,
            run_timeout_seconds: None,
            step_timeout_seconds: None,
        },
        put_at: Timestamp::from_millis(100),
        put_by: emitter(),
    };
    t.put_function(&old).unwrap();
    t.0.execute_batch(
        "CREATE TRIGGER refuse BEFORE DELETE ON function_triggers
         BEGIN SELECT RAISE(ABORT, 'refused trigger delete'); END",
    )
    .unwrap();
    let new = Function {
        definition: Definition {
            code: "v2".into(),
            triggers: Vec::new(),
            ..old.definition.clone()
        },
        put_at: Timestamp::from_millis(200),
        ..old.clone()
    };
    let refused = t.put_function(&new).unwrap_err();
    assert_eq!(refused.to_string(), "refused trigger delete");
    assert_eq!(
        t.function("charge").unwrap(),
        Some(old),
        "the old function, triggers and all"
    );
}
