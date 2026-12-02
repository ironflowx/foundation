//! `journal.feature`, on the engine and, but for what is `@local`, through the door. Each record
//! a step makes is a second after the last, so an entry's time names its record.

use std::fmt;
use std::path::{Path, PathBuf};

use cucumber::gherkin::Step;
use cucumber::{World, given, then, when};
use ironflowx_cell::ManualClock;
use ironflowx_core::{Clock, Emitter, ErrorKind, Scope, Secret, Timestamp};
use ironflowx_execution as execution;
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CreateKeyRequest, FailRunRequest, FailRunResponse, FailStepRequest,
    FailStepResponse, GetRunJournalRequest, GetRunRequest, HeartbeatRequest, JournalEntry,
    JournalKind, OpError, Operations, PutFunctionRequest, ReleaseRunRequest, Run, RunError,
    RunStatus, StartRunRequest, StepRef,
};
use tempfile::TempDir;

use super::adapter::{Adapter, Served};

/// How many cases pass on the engine, and through the door; and how many are pending.
pub const RUNS: (usize, usize) = (14, 13);
pub const PENDING: (usize, usize) = (4, 3);

const T: i64 = 1_800_000_000_000;

#[derive(World)]
#[world(init = Self::new)]
pub struct Journal {
    remote: bool,
    clock: ManualClock,
    // Before `dir`: the engine must close before its directory goes.
    ops: Option<Adapter>,
    dir: TempDir,
    bootstrap: Option<String>,
    operator: Option<String>,
    executor: Option<String>,
    another: Option<String>,
    /// The run a scenario is about, and every run it started, in order.
    run_id: Option<String>,
    runs: Vec<String>,
    lease: Option<String>,
    claim: Option<Claim>,
    /// The time of each record the scenario made, in order.
    at: Vec<Timestamp>,
    /// When the last release or retry made the run due.
    due: Option<Timestamp>,
    /// What the last begin sent, and the last step completion.
    input: Vec<u8>,
    output: Vec<u8>,
    /// Each position's step name, as the execution began it.
    names: std::collections::BTreeMap<u32, String>,
    /// What the last journal read answered, and the journals read before a change.
    read: Option<Result<Vec<JournalEntry>, OpError>>,
    before: Vec<Vec<JournalEntry>>,
    replayed: Option<execution::Run>,
}

impl fmt::Debug for Journal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Journal")
            .field("run_id", &self.run_id)
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

impl Served for Journal {
    fn set_remote(&mut self, remote: bool) {
        self.remote = remote;
    }

    fn take_ops(&mut self) -> Option<Adapter> {
        self.ops.take()
    }
}

fn call(key: &str) -> Call {
    Call::with_key(Secret::new(key.to_owned()))
}

/// The emitter a key's records name: its ID, from its text `ixk_<ID>_<secret>`.
fn by(key: &str) -> Emitter {
    format!("key:{}", &key[4..40]).parse().unwrap()
}

impl Journal {
    fn new() -> Self {
        Self {
            remote: false,
            clock: ManualClock::new(Timestamp::from_millis(T)),
            ops: None,
            dir: tempfile::tempdir().unwrap(),
            bootstrap: None,
            operator: None,
            executor: None,
            another: None,
            run_id: None,
            runs: Vec::new(),
            lease: None,
            claim: None,
            at: Vec::new(),
            due: None,
            input: Vec::new(),
            output: Vec::new(),
            names: std::collections::BTreeMap::new(),
            read: None,
            before: Vec::new(),
            replayed: None,
        }
    }

    fn ops(&self) -> &Adapter {
        self.ops.as_ref().expect("a fresh engine")
    }

    /// The next record's time: a second after the last.
    fn tick(&mut self) {
        self.clock.step(1_000);
        self.at.push(self.clock.now());
    }

    async fn create(&self, scopes: &[Scope]) -> String {
        let bootstrap = call(self.bootstrap.as_ref().expect("the bootstrap key"));
        let req = CreateKeyRequest {
            scopes: scopes.iter().copied().collect(),
            ..CreateKeyRequest::default()
        };
        let created = self.ops().create_key(&bootstrap, req).await.unwrap();
        created.key.expose().to_owned()
    }

    fn operator(&self) -> Call {
        call(self.operator.as_ref().expect("an operator"))
    }

    fn executor(&self) -> Call {
        call(self.executor.as_ref().expect("an executor"))
    }

    fn run_id(&self) -> String {
        self.run_id.clone().expect("a run")
    }

    fn lease(&self) -> String {
        self.lease.clone().expect("a lease")
    }

    async fn put(&self, name: &str) {
        let req = PutFunctionRequest {
            name: name.into(),
            code: "v1".into(),
            ..PutFunctionRequest::default()
        };
        self.ops()
            .put_function(&self.operator(), req)
            .await
            .unwrap();
    }

    async fn start(&mut self, function: &str) {
        self.tick();
        let req = StartRunRequest {
            function: function.into(),
            ..StartRunRequest::default()
        };
        let started = self.ops().start_run(&self.operator(), req).await.unwrap();
        self.run_id = Some(started.run_id.to_string());
        self.runs.push(started.run_id.to_string());
    }

    async fn get(&self) -> Run {
        let req = GetRunRequest {
            run_id: self.run_id(),
        };
        self.ops().get_run(&self.operator(), req).await.unwrap()
    }

    /// `cx` claims the scenario's run, of `function`, with a 10 second lease: the run's lease.
    async fn claim_as(&mut self, cx: &Call, function: &str) {
        self.tick();
        let req = ClaimRunRequest {
            functions: vec![format!("{function}@v1")],
            lease_seconds: Some(10),
            wait_seconds: Some(0),
        };
        let run_id = self.run_id();
        let operator = self.operator();
        let claim = super::claim::claim_after_fold(self.ops(), &operator, Some(&run_id), cx, req);
        let claim = claim.await.unwrap().expect("the run is due");
        assert_eq!(claim.lease.run.to_string(), run_id);
        self.lease = Some(claim.lease.to_string());
        self.claim = Some(claim);
    }

    async fn claim(&mut self) {
        self.claim_as(&self.executor(), "charge").await;
    }

    async fn begin(&mut self, position: u32, name: &str, input: Option<&str>) -> BeginStepResponse {
        self.tick();
        let req = BeginStepRequest {
            lease: self.lease(),
            position,
            name: name.into(),
            once: false,
            input: input.map(|i| i.as_bytes().to_vec()),
        };
        self.input = input.unwrap_or_default().as_bytes().to_vec();
        self.names.insert(position, name.into());
        self.ops().begin_step(&self.executor(), req).await.unwrap()
    }

    async fn complete_step(&mut self, position: u32, output: &str) {
        self.tick();
        self.output = output.as_bytes().to_vec();
        let req = CompleteStepRequest {
            lease: self.lease(),
            position,
            output: Some(self.output.clone()),
        };
        self.ops()
            .complete_step(&self.executor(), req)
            .await
            .unwrap();
    }

    /// Begins step `position` and completes it with `output`.
    async fn completes(&mut self, position: u32, name: &str, output: &str) {
        let begun = self.begin(position, name, None).await;
        assert_eq!(begun, BeginStepResponse::Run { attempt: 1 }, "{position}");
        self.complete_step(position, output).await;
    }

    async fn end(&mut self, steps: u32, output: Option<&str>) {
        self.tick();
        let req = CompleteRunRequest {
            lease: self.lease(),
            steps,
            output: output.map(|o| o.as_bytes().to_vec()),
        };
        self.ops()
            .complete_run(&self.executor(), req)
            .await
            .unwrap();
    }

    async fn fail_step(&mut self, position: u32, code: &str, final_failure: bool) {
        let message = format!("{code} at step {position}");
        self.fail_step_saying(position, code, &message, final_failure)
            .await;
    }

    async fn fail_step_saying(
        &mut self,
        position: u32,
        code: &str,
        message: &str,
        final_failure: bool,
    ) {
        self.tick();
        let req = FailStepRequest {
            lease: self.lease(),
            position,
            code: Some(code.into()),
            message: message.into(),
            final_failure,
            retry_after_seconds: None,
        };
        let recorded = RunError {
            code: Some(code.into()),
            message: req.message.clone(),
            step: Some(StepRef {
                position,
                name: self.names[&position].clone(),
            }),
        };
        match self.ops().fail_step(&self.executor(), req).await.unwrap() {
            FailStepResponse::Retry { due_at } if !final_failure => self.due = Some(due_at),
            // A final failure answers the error it recorded, its step named.
            FailStepResponse::Failed { error } if final_failure => assert_eq!(error, recorded),
            other => panic!("final {final_failure} answered {other:?}"),
        }
    }

    async fn fail_run(&mut self, req: FailRunRequest) -> FailRunResponse {
        self.tick();
        let req = FailRunRequest {
            lease: self.lease(),
            ..req
        };
        let answer = self.ops().fail_run(&self.executor(), req).await.unwrap();
        if let FailRunResponse::Retry { due_at } = answer {
            self.due = Some(due_at);
        }
        answer
    }

    /// The run's journal as `cx` reads it.
    async fn journal_as(&self, cx: &Call, run_id: String) -> Result<Vec<JournalEntry>, OpError> {
        let req = GetRunJournalRequest { run_id };
        let page = self.ops().get_run_journal(cx, req).await?;
        Ok(page.entries)
    }

    async fn journal(&self) -> Vec<JournalEntry> {
        self.journal_as(&self.operator(), self.run_id())
            .await
            .unwrap()
    }

    fn entries(&self) -> &[JournalEntry] {
        match self.read.as_ref().expect("a journal read") {
            Ok(entries) => entries,
            Err(e) => panic!("the read was refused: {e:?}"),
        }
    }

    fn last(&self) -> &JournalKind {
        &self.entries().last().expect("an entry").kind
    }

    fn refused(&self, kind: ErrorKind) {
        match self.read.as_ref().expect("a journal read") {
            Err(e) if e.kind == kind => {}
            other => panic!("expected {kind:?}, got {other:?}"),
        }
    }

    /// Steps the clock to when the run is due.
    fn come_due(&mut self) {
        let due = self.due.expect("a due time");
        self.clock
            .step(due.as_millis() - self.clock.now().as_millis());
    }
}

// ---- Replaying ----

fn error_of(e: RunError) -> execution::RunError {
    execution::RunError {
        code: e.code,
        message: e.message,
        step: e.step.map(|s| execution::StepRef {
            position: s.position,
            name: s.name,
        }),
    }
}

/// An entry as `replay` takes it. A run's sequence is not in its journal or its read: 0.
fn entry_of(e: JournalEntry) -> execution::JournalEntry {
    use execution::JournalKind as K;
    let kind = match e.kind {
        JournalKind::Created {
            function,
            code,
            input,
            event_id,
        } => K::Created {
            sequence: 0,
            function,
            code,
            origin: match event_id {
                Some(id) => execution::Origin::Event(id),
                None => execution::Origin::Input(input.expect("a started run's input")),
            },
        },
        JournalKind::Claimed {
            execution,
            lease_until,
            lost_leases,
        } => K::Claimed {
            execution,
            lease_until,
            lost_leases,
        },
        JournalKind::Released { execution, due_at } => K::Released { execution, due_at },
        JournalKind::StepBegan {
            execution,
            position,
            name,
            once,
            input,
        } => K::StepBegan {
            execution,
            position,
            name,
            once,
            input,
        },
        JournalKind::StepCompleted {
            execution,
            position,
            output,
        } => K::StepCompleted {
            execution,
            position,
            output,
        },
        JournalKind::StepFailed {
            execution,
            position,
            error,
            attempt,
            final_failure,
            due_at,
        } => K::StepFailed {
            execution,
            position,
            error: error_of(error),
            attempt,
            final_failure,
            due_at,
        },
        JournalKind::BodyFailed {
            execution,
            error,
            attempt,
            due_at,
        } => K::BodyFailed {
            execution,
            error: error_of(error),
            attempt,
            due_at,
        },
        JournalKind::Completed { execution, output } => K::Completed { execution, output },
        JournalKind::Failed {
            execution,
            error,
            lost_leases,
            body_failures,
        } => K::Failed {
            execution,
            error: error_of(error),
            lost_leases,
            body_failures,
        },
    };
    execution::JournalEntry {
        number: e.number,
        at: e.at,
        by: e.by,
        kind,
    }
}

fn replay(run: &str, entries: &[JournalEntry]) -> execution::Run {
    let entries = entries.iter().cloned().map(entry_of);
    execution::replay(run.parse().unwrap(), entries)
}

/// A replayed run as `GetRun` reads it, with `lease_until`, which no entry holds, from `got`.
fn as_read(r: execution::Run, got: &Run) -> Run {
    let (input, event_id) = match r.origin {
        execution::Origin::Input(input) => (Some(input), None),
        execution::Origin::Event(id) => (None, Some(id)),
    };
    Run {
        run_id: r.id,
        function: r.function,
        code: r.code,
        status: match r.status {
            execution::Status::Queued => RunStatus::Queued,
            execution::Status::Running => RunStatus::Running,
            execution::Status::Completed => RunStatus::Completed,
            execution::Status::Failed => RunStatus::Failed,
        },
        input,
        created_at: r.created_at,
        created_by: r.created_by,
        due_at: r.due_at,
        execution: r.execution,
        lease_until: got.lease_until,
        steps: r.steps,
        step: r.step,
        lost_leases: r.lost_leases,
        body_failures: r.body_failures,
        output: r.output,
        error: r.error.map(|e| RunError {
            code: e.code,
            message: e.message,
            step: e.step.map(|s| StepRef {
                position: s.position,
                name: s.name,
            }),
        }),
        ended_at: r.ended_at,
        event_id,
    }
}

fn kind_name(kind: &JournalKind) -> &'static str {
    match kind {
        JournalKind::Created { .. } => "created",
        JournalKind::Claimed { .. } => "claimed",
        JournalKind::Released { .. } => "released",
        JournalKind::StepBegan { .. } => "step_began",
        JournalKind::StepCompleted { .. } => "step_completed",
        JournalKind::StepFailed { .. } => "step_failed",
        JournalKind::BodyFailed { .. } => "body_failed",
        JournalKind::Completed { .. } => "completed",
        JournalKind::Failed { .. } => "failed",
    }
}

fn read_db(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|n| n == "read.db") {
            return Some(path);
        }
        if path.is_dir()
            && let Some(found) = read_db(&path)
        {
            return Some(found);
        }
    }
    None
}

// ---- Background ----

#[given("a fresh engine")]
async fn fresh(w: &mut Journal) {
    if w.remote {
        let data = w.dir.path().join("data");
        let (served, key) = Adapter::served_on(&data, w.clock.clone()).await;
        w.bootstrap = Some(key);
        w.ops = Some(served);
        return;
    }
    let opened = Engine::open(w.dir.path(), w.clock.clone(), None)
        .await
        .unwrap();
    let minted = opened.minted.expect("a fresh engine mints");
    w.bootstrap = Some(minted.expose().to_owned());
    w.ops = Some(Adapter::Engine(opened.engine));
}

#[given(regex = r#"^function "charge" with code "v1", no trigger and no policy$"#)]
async fn charge(w: &mut Journal) {
    // The operator puts it, once the Background has made the operator.
    w.operator = Some(w.create(&[Scope::Read, Scope::Write]).await);
    w.put("charge").await;
}

#[given(regex = r#"^an executor with scope "execute"$"#)]
async fn executor(w: &mut Journal) {
    w.executor = Some(w.create(&[Scope::Execute]).await);
}

#[given(regex = r#"^an operator with scopes "read" and "write"$"#)]
fn operator(w: &mut Journal) {
    assert!(w.operator.is_some(), "the operator put \"charge\"");
}

// ---- Givens ----

#[given(regex = r#"^a run of "charge" was started(?: by the operator)?$"#)]
async fn started(w: &mut Journal) {
    w.start("charge").await;
}

#[given(
    regex = r#"^an execution completed step 1 "reserve" with output (.+) and completed the run with output (.+)$"#
)]
async fn completed_one(w: &mut Journal, output: String, run: String) {
    w.claim().await;
    w.completes(1, "reserve", &output).await;
    w.end(1, Some(&run)).await;
}

#[given(regex = r#"^an execution began step 1 "reserve" with input (.+)$"#)]
async fn began_with_input(w: &mut Journal, input: String) {
    w.start("charge").await;
    w.claim().await;
    w.begin(1, "reserve", Some(&input)).await;
}

#[given(regex = r"^it completed the step with output (.+)$")]
async fn completed_step(w: &mut Journal, output: String) {
    w.complete_step(1, &output).await;
}

#[given(
    regex = r#"^an execution began step 1 "pay"( and its lease's deadline passed| and released its run)?$"#
)]
async fn began_pay(w: &mut Journal, then: String) {
    w.start("charge").await;
    w.claim().await;
    w.begin(1, "pay", None).await;
    if then.contains("deadline") {
        w.clock.step(10_001);
    } else if then.contains("released") {
        w.tick();
        let req = ReleaseRunRequest { lease: w.lease() };
        w.due = Some(w.ops().release_run(&w.executor(), req).await.unwrap());
    }
}

#[given(regex = r#"^an execution failed step 1 "pay" for good with code "([^"]+)"$"#)]
async fn failed_for_good(w: &mut Journal, code: String) {
    w.start("charge").await;
    w.claim().await;
    w.begin(1, "pay", None).await;
    w.fail_step(1, &code, true).await;
}

#[given(
    regex = r#"^(\d+) executions each failed step 1 "pay" with code "declined" and a message that names its number, the last for good$"#
)]
async fn failed_each(w: &mut Journal, n: u32) {
    w.start("charge").await;
    for k in 1..=n {
        w.claim().await;
        w.begin(1, "pay", None).await;
        let message = format!("declined, attempt {k}");
        w.fail_step_saying(1, "declined", &message, k == n).await;
        if k < n {
            w.come_due();
        }
    }
}

#[given("it failed the run naming step 1")]
async fn failed_run_naming(w: &mut Journal) {
    let req = FailRunRequest {
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    let answer = w.fail_run(req).await;
    assert!(matches!(answer, FailRunResponse::Ended(_)), "{answer:?}");
}

#[given(regex = r#"^function "plain" with code "v1", put with a name, a label and nothing else$"#)]
async fn plain(w: &mut Journal) {
    w.put("plain").await;
}

#[given(regex = r#"^an execution of "plain" completed one step and the run$"#)]
async fn plain_completed(w: &mut Journal) {
    w.start("plain").await;
    w.claim_as(&w.executor(), "plain").await;
    w.completes(1, "only", "1").await;
    w.end(1, None).await;
}

#[given(
    regex = r#"^an execution completed step 1 "reserve", then failed step 2 "pay" and was retried, then completed step 2 and the run$"#
)]
async fn retried_step(w: &mut Journal) {
    w.start("charge").await;
    w.claim().await;
    w.completes(1, "reserve", "1").await;
    w.begin(2, "pay", None).await;
    w.fail_step(2, "declined", false).await;
    w.come_due();
    w.claim().await;
    let replayed = w.begin(1, "reserve", None).await;
    assert!(
        matches!(replayed, BeginStepResponse::Completed { .. }),
        "{replayed:?}"
    );
    let begun = w.begin(2, "pay", None).await;
    assert_eq!(begun, BeginStepResponse::Run { attempt: 2 });
    w.complete_step(2, "2").await;
    w.end(2, None).await;
}

#[given(
    regex = r#"^an execution completed step 1 "reserve", then failed the run with code "([^"]+)", to be retried$"#
)]
async fn body_failed(w: &mut Journal, code: String) {
    w.start("charge").await;
    w.claim().await;
    w.completes(1, "reserve", "1").await;
    let req = FailRunRequest {
        code: Some(code),
        message: Some("a bug".into()),
        ..FailRunRequest::default()
    };
    let answer = w.fail_run(req).await;
    assert!(
        matches!(answer, FailRunResponse::Retry { .. }),
        "{answer:?}"
    );
}

#[given(
    regex = r#"^three runs of "charge", one completed, one failed and one queued for a retry$"#
)]
async fn three_runs(w: &mut Journal) {
    w.start("charge").await;
    w.claim().await;
    w.completes(1, "reserve", "1").await;
    w.end(1, Some("{\"ok\": true}")).await;
    w.start("charge").await;
    w.claim().await;
    w.begin(1, "pay", None).await;
    w.fail_step(1, "declined", true).await;
    let req = FailRunRequest {
        failed_step: Some(1),
        ..FailRunRequest::default()
    };
    w.fail_run(req).await;
    w.start("charge").await;
    w.claim().await;
    w.begin(1, "pay", None).await;
    w.fail_step(1, "declined", false).await;
}

#[given("the operator read each run's journal")]
async fn read_each(w: &mut Journal) {
    for run in w.runs.clone() {
        let journal = w.journal_as(&w.operator(), run).await.unwrap();
        w.before.push(journal);
    }
}

// ---- Reads ----

#[when(regex = r"^the operator reads (?:the|that) run's journal$")]
#[given("the operator read the run's journal")]
async fn reads(w: &mut Journal) {
    let journal = w.journal().await;
    w.before = vec![journal.clone()];
    w.read = Some(Ok(journal));
}

#[when("the executor reads the run's journal")]
async fn executor_reads(w: &mut Journal) {
    w.read = Some(w.journal_as(&w.executor(), w.run_id()).await);
}

#[when(regex = r#"^a key with scope "read" alone reads the run's journal$"#)]
async fn reader_reads(w: &mut Journal) {
    let reader = call(&w.create(&[Scope::Read]).await);
    w.read = Some(w.journal_as(&reader, w.run_id()).await);
}

#[when("the operator reads the journal of a run that does not exist")]
async fn reads_unknown(w: &mut Journal) {
    let unknown = "0190b5f0-0000-7000-8000-000000000099".to_owned();
    w.read = Some(w.journal_as(&w.operator(), unknown).await);
}

#[when("the operator reads the journal of a run ID that does not parse")]
async fn reads_unparsed(w: &mut Journal) {
    w.read = Some(w.journal_as(&w.operator(), "run-1".into()).await);
}

#[then("the read is refused as permission denied")]
fn permission_denied(w: &mut Journal) {
    w.refused(ErrorKind::PermissionDenied);
}

#[then("the read is refused as not found")]
fn not_found(w: &mut Journal) {
    w.refused(ErrorKind::NotFound);
}

// ---- What it holds ----

#[then("its entries are, in order:")]
fn entries_are(w: &mut Journal, step: &Step) {
    let table = step.table.as_ref().expect("a table");
    let operator = by(w.operator.as_ref().unwrap());
    let executor = by(w.executor.as_ref().unwrap());
    let expected: Vec<(u64, String, Emitter)> = table.rows[1..]
        .iter()
        .map(|row| {
            let who = match row[2].as_str() {
                "the operator" => operator.clone(),
                "the executor" => executor.clone(),
                other => panic!("who is {other}?"),
            };
            (row[0].parse().unwrap(), row[1].clone(), who)
        })
        .collect();
    let got: Vec<_> = w
        .entries()
        .iter()
        .map(|e| (e.number, kind_name(&e.kind).to_owned(), e.by.clone()))
        .collect();
    assert_eq!(got, expected);
}

#[then("every entry has the time of its record")]
fn times(w: &mut Journal) {
    let got: Vec<_> = w.entries().iter().map(|e| e.at).collect();
    assert_eq!(got, w.at);
}

#[then("replaying the entries gives the run as the operator gets it")]
async fn replays_to_the_run(w: &mut Journal) {
    let entries = w.journal().await;
    let got = w.get().await;
    assert_eq!(as_read(replay(&w.run_id(), &entries), &got), got);
}

#[then("the step_began entry has that input, byte for byte")]
fn began_input(w: &mut Journal) {
    let input = w.entries().iter().find_map(|e| match &e.kind {
        JournalKind::StepBegan { input, .. } => Some(input.clone()),
        _ => None,
    });
    assert_eq!(input, Some(Some(w.input.clone())));
}

#[then("the step_completed entry has that output, byte for byte")]
fn completed_output(w: &mut Journal) {
    let output = w.entries().iter().find_map(|e| match &e.kind {
        JournalKind::StepCompleted { output, .. } => Some(output.clone()),
        _ => None,
    });
    assert_eq!(output, Some(w.output.clone()));
}

#[when("another executor claims the run")]
async fn another_claims(w: &mut Journal) {
    w.another = Some(w.create(&[Scope::Execute]).await);
    let another = call(w.another.as_ref().unwrap());
    w.claim_as(&another, "charge").await;
}

#[then("the journal's last entry is claimed, with execution 2, lost_lease true and lost_leases 1")]
async fn lost_lease_claim(w: &mut Journal) {
    w.read = Some(Ok(w.journal().await));
    let lease_until = w.claim.as_ref().unwrap().lease_until;
    let expected = JournalKind::Claimed {
        execution: 2,
        lease_until,
        lost_leases: Some(1),
    };
    assert_eq!(w.last(), &expected);
}

#[then("its last entry is released, with execution 1 and the time the run is due")]
fn released(w: &mut Journal) {
    let expected = JournalKind::Released {
        execution: 1,
        due_at: w.due.unwrap(),
    };
    assert_eq!(w.last(), &expected);
}

#[when("the executor sends 5 heartbeats for its lease")]
async fn heartbeats(w: &mut Journal) {
    for _ in 0..5 {
        w.clock.step(1_000);
        let req = HeartbeatRequest {
            leases: vec![w.lease()],
        };
        let beat = w.ops().heartbeat(&w.executor(), req).await.unwrap();
        assert!(beat.results[0].is_ok(), "{beat:?}");
    }
}

#[then("the journal is as it was")]
async fn as_it_was(w: &mut Journal) {
    assert_eq!(w.journal().await, w.before[0]);
}

#[then("the run reads with a later lease deadline")]
async fn later_deadline(w: &mut Journal) {
    // The last heartbeat's time plus the claim's 10 seconds: each renewal was written.
    let renewed = Timestamp::from_millis(w.clock.now().as_millis() + 10_000);
    let run = w.get().await;
    assert_eq!(run.lease_until, Some(renewed), "{run:?}");
}

#[then("it holds one entry, created, with the run's input")]
async fn one_created(w: &mut Journal) {
    let run = w.get().await;
    let expected = JournalKind::Created {
        function: "charge".into(),
        code: "v1".into(),
        input: run.input,
        event_id: None,
    };
    let kinds: Vec<_> = w.entries().iter().map(|e| &e.kind).collect();
    assert_eq!(kinds, [&expected]);
}

#[then(
    regex = r#"^its last two entries are step_failed, final, and failed, both with code "([^"]+)"$"#
)]
fn failed_last(w: &mut Journal, code: String) {
    let entries = w.entries();
    let [.., step, run] = entries else {
        panic!("two entries: {entries:?}")
    };
    let JournalKind::StepFailed {
        error,
        final_failure: true,
        due_at: None,
        ..
    } = &step.kind
    else {
        panic!("a final step failure: {step:?}")
    };
    assert_eq!(error.code.as_deref(), Some(code.as_str()));
    let JournalKind::Failed { error, .. } = &run.kind else {
        panic!("a failure: {run:?}")
    };
    assert_eq!(error.code.as_deref(), Some(code.as_str()));
}

#[then(
    regex = r"^it holds (\d+) step_began and (\d+) step_failed entries, the failures with attempts 1 to (\d+) and each its own message$"
)]
fn every_failure(w: &mut Journal, began: usize, failed: usize, last: u32) {
    let entries = w.entries();
    let begun = entries
        .iter()
        .filter(|e| matches!(e.kind, JournalKind::StepBegan { .. }));
    assert_eq!(begun.count(), began, "{entries:?}");
    let failures: Vec<_> = entries
        .iter()
        .filter_map(|e| match &e.kind {
            JournalKind::StepFailed { attempt, error, .. } => {
                Some((*attempt, error.message.clone()))
            }
            _ => None,
        })
        .collect();
    let expected: Vec<_> = (1..=last)
        .map(|k| (k, format!("declined, attempt {k}")))
        .collect();
    assert_eq!(failures.len(), failed);
    assert_eq!(failures, expected);
}

#[then("the last one is final")]
fn last_final(w: &mut Journal) {
    let last = w.entries().iter().rev().find_map(|e| match e.kind {
        JournalKind::StepFailed { final_failure, .. } => Some(final_failure),
        _ => None,
    });
    assert_eq!(last, Some(true));
}

#[then("it holds the run's five entries")]
fn five(w: &mut Journal) {
    let kinds: Vec<_> = w.entries().iter().map(|e| kind_name(&e.kind)).collect();
    let expected = [
        "created",
        "claimed",
        "step_began",
        "step_completed",
        "completed",
    ];
    assert_eq!(kinds, expected);
}

#[then("it holds one entry")]
fn one(w: &mut Journal) {
    assert_eq!(w.entries().len(), 1);
}

#[when("the operator replays the journal's entries up to the retry")]
async fn replays_to_retry(w: &mut Journal) {
    let entries = w.journal().await;
    let retry = entries
        .iter()
        .position(|e| matches!(e.kind, JournalKind::StepFailed { .. }))
        .expect("a retried failure");
    w.replayed = Some(replay(&w.run_id(), &entries[..=retry]));
    w.read = Some(Ok(entries[..=retry].to_vec()));
}

#[then("they give a queued run with 2 steps, step 2 open, and one failure of step 2")]
fn queued_for_retry(w: &mut Journal) {
    let r = w.replayed.take().unwrap();
    let failed = r
        .error
        .as_ref()
        .and_then(|e| e.step.as_ref())
        .map(|s| s.position);
    assert_eq!(
        (r.status, r.steps, r.step.as_deref(), r.retry, failed),
        (
            execution::Status::Queued,
            2,
            Some("pay"),
            Some(execution::RetryTarget::Step(2)),
            Some(2)
        )
    );
    // The one failure is step 2's first attempt.
    let failures: Vec<_> = w
        .entries()
        .iter()
        .filter_map(|e| match e.kind {
            JournalKind::StepFailed {
                position, attempt, ..
            } => Some((position, attempt)),
            _ => None,
        })
        .collect();
    assert_eq!(failures, [(2, 1)]);
}

#[when("the engine is closed, its read store is deleted, and it is opened again")]
async fn rebuilt(w: &mut Journal) {
    assert!(!w.remote, "a restart is @local");
    w.ops.take().expect("an engine").close().await;
    let db = read_db(w.dir.path()).expect("a read store");
    std::fs::remove_file(db).unwrap();
    let opened = Engine::open(w.dir.path(), w.clock.clone(), None)
        .await
        .unwrap();
    w.ops = Some(Adapter::Engine(opened.engine));
}

#[then("each run's journal is as it was, entry for entry")]
async fn same_journals(w: &mut Journal) {
    let mut after = Vec::new();
    for run in w.runs.clone() {
        after.push(w.journal_as(&w.operator(), run).await.unwrap());
    }
    assert_eq!(after, w.before);
    // Completed, failed and queued for a retry: each run's every entry.
    let lengths: Vec<_> = after.iter().map(Vec::len).collect();
    assert_eq!(lengths, [5, 5, 4], "{after:?}");
}

#[then(
    regex = r#"^its last entry is body_failed, with execution 1, code "([^"]+)", attempt 1 and the time the run is due$"#
)]
fn body_failed_last(w: &mut Journal, code: String) {
    let JournalKind::BodyFailed {
        execution,
        error,
        attempt,
        due_at,
    } = w.last()
    else {
        panic!("a body failure: {:?}", w.last())
    };
    // The whole error the execution reported: its code, its message and no step.
    let reported = RunError {
        code: Some(code),
        message: "a bug".into(),
        step: None,
    };
    assert_eq!(
        (*execution, error, *attempt, Some(*due_at)),
        (1, &reported, 1, w.due)
    );
}
