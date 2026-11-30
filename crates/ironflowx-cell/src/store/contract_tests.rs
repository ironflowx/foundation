//! Run the shared contract on SQL, with the same transaction boundary as a fold.

use super::*;

struct SqlTables(Connection);

impl SqlTables {
    fn empty() -> Self {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        // Make missing ordering visible even if the planner would normally produce it.
        conn.pragma_update(None, "reverse_unordered_selects", true)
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
        fn create_run(run: &Run);
        fn claim(run: RunId, execution: u32, lease_until: Timestamp, lease_seconds: u32, by: &Emitter);
        fn renew(run: RunId, lease_until: Timestamp);
        fn lose_lease(run: RunId, lost_leases: u32);
        fn release(run: RunId, at: Timestamp);
        fn begin_step(run: RunId, step: &Step);
        fn complete_step(run: RunId, position: u32, output: &[u8]);
        fn fail_step(run: RunId, position: u32, error: &RunError, counts: bool);
        fn retry(run: RunId, error: &RunError, due_at: Timestamp, target: RetryTarget);
        fn terminal_failure_reported(run: RunId, body: bool);
        fn complete_run(run: RunId, output: &[u8], at: Timestamp);
        fn fail_run(run: RunId, error: &RunError, at: Timestamp);
        fn start_key(key: &str, run: RunId);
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
        fn runs_before(function: Option<&str>, status: Option<Status>, event: Option<EventId>, before: Option<u64>, limit: u32) -> Vec<RunSummary>;
        fn step(run: RunId, position: u32) -> Step;
        fn triggered(event: &str) -> Vec<(String, String)>;
        fn run_event(id: EventId) -> Event;
        fn last_run_sequence() -> u64;
        fn claimable(pairs: &[(String, String)], now: Timestamp, opened: Timestamp, skip: u32) -> Option<Run>;
    }
}

#[test]
fn sql_tables_follow_the_contract() {
    ironflowx_execution::contract::run(SqlTables::empty);
}

fn begin_first_step(t: &mut SqlTables) -> (RunId, Step) {
    use ironflowx_execution::{Entry, fold};

    let run = "0190b5f0-0000-7000-8000-000000000001".parse().unwrap();
    let at = Timestamp::from_millis(100);
    let by = "key:0190b5f0-0000-7000-8000-000000000001".parse().unwrap();
    let created = Entry::RunCreated {
        run,
        sequence: 1,
        function: "charge".into(),
        code: "v1".into(),
        origin: Origin::Input(b"null".to_vec()),
    };
    fold(t, &created.into(), at, &by).unwrap();
    t.claim(run, 1, Timestamp::from_millis(10_100), 10, &by)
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
    };
    t.begin_step(run, &step).unwrap();
    (run, step)
}

#[test]
#[ignore = "production bug ironflowx/foundation#308"]
fn known_step_and_run_failure_should_match_without_a_step_reference() {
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
#[ignore = "production bug ironflowx/foundation#309"]
fn known_rebegin_should_refuse_a_missing_counted_step() {
    let mut t = SqlTables::empty();
    let (run, step) = begin_first_step(&mut t);
    t.0.execute("DELETE FROM steps WHERE run_id = ?1", [run.to_string()])
        .unwrap();
    let before = t.run(run).unwrap().unwrap();
    assert_eq!(before.steps, 1);
    assert!(t.step(run, 1).is_err());
    let replacement = Step {
        name: "another-step".into(),
        execution: 2,
        ..step
    };
    assert!(
        t.begin_step(run, &replacement).is_err(),
        "begin repaired a missing step"
    );
    assert_eq!(t.run(run).unwrap().unwrap(), before);
    assert!(t.step(run, 1).is_err());
}
