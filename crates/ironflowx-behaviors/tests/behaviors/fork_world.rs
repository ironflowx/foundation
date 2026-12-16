//! Engine, clock and calls for the fork scenarios.
use std::fmt;

use cucumber::{World, given, then, when};
use ironflowx_cell::ManualClock;
use ironflowx_core::{Clock, Emitter, ErrorKind, Scope, Secret, Timestamp};

use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CreateKeyRequest, FailRunRequest, FailRunResponse, FailStepRequest,
    FailStepResponse, GetRunJournalRequest, GetRunRequest, JournalEntry, JournalKind, OpError,
    Operations, PutFunctionRequest, ReleaseRunRequest, Run, RunError, RunStatus, StartRunRequest,
    StepRef,
};
use tempfile::TempDir;

use super::adapter::{Adapter, Served};

const T: i64 = 1_800_000_000_000;

#[derive(World)]
#[world(init = Self::new)]
pub struct ForkWorld {
    fork: fork::Fork,
    remote: bool,
    clock: ManualClock,
    // Before `dir`: the engine must close before its directory goes.
    ops: Option<Adapter>,
    dir: TempDir,
    bootstrap: Option<String>,
    operator: Option<String>,
    executor: Option<String>,

    /// The run a scenario is about, and every run it started, in order.
    run_id: Option<String>,
    runs: Vec<String>,
    lease: Option<String>,
    claim: Option<Claim>,
    /// When the last release or retry made the run due.
    due: Option<Timestamp>,
    /// Each position's step name, as the execution began it.
    names: std::collections::BTreeMap<u32, String>,
    /// What the last journal read answered.
    read: Option<Result<Vec<JournalEntry>, OpError>>,
}

impl fmt::Debug for ForkWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForkWorld")
            .field("run_id", &self.run_id)
            .field("read", &self.read)
            .finish_non_exhaustive()
    }
}

impl Served for ForkWorld {
    fn set_remote(&mut self, remote: bool) {
        self.remote = remote;
    }

    fn take_ops(&mut self) -> Option<Adapter> {
        self.ops.take()
    }
}

impl super::runs::Scratch for ForkWorld {
    fn dir(&mut self) -> &mut TempDir {
        &mut self.dir
    }
}

fn call(key: &str) -> Call {
    Call::with_key(Secret::new(key.to_owned()))
}

/// The emitter a key's records name: its ID, from its text `ixk_<ID>_<secret>`.
fn by(key: &str) -> Emitter {
    format!("key:{}", &key[4..40]).parse().unwrap()
}

impl ForkWorld {
    async fn new() -> Self {
        Self {
            fork: fork::Fork::default(),
            remote: false,
            clock: ManualClock::new(Timestamp::from_millis(T)),
            ops: None,
            dir: super::runs::scratch_dir().await,
            bootstrap: None,
            operator: None,
            executor: None,

            run_id: None,
            runs: Vec::new(),
            lease: None,
            claim: None,
            due: None,
            names: std::collections::BTreeMap::new(),
            read: None,
        }
    }

    fn ops(&self) -> &Adapter {
        self.ops.as_ref().expect("a fresh engine")
    }

    /// The next record's time: a second after the last.
    fn tick(&mut self) {
        self.clock.step(1_000);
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
            ..GetRunRequest::default()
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
            sleep_seconds: None,
            sleep_until: None,
            timeout_seconds: None,
        };
        self.names.insert(position, name.into());
        self.ops().begin_step(&self.executor(), req).await.unwrap()
    }

    async fn complete_step(&mut self, position: u32, output: &str) {
        self.tick();
        let req = CompleteStepRequest {
            lease: self.lease(),
            position,
            output: Some(output.as_bytes().to_vec()),
        };
        self.ops()
            .complete_step(&self.executor(), req)
            .await
            .unwrap();
    }

    /// Begins step `position` and completes it with `output`.
    async fn completes(&mut self, position: u32, name: &str, output: &str) {
        let begun = self.begin(position, name, None).await;
        assert_eq!(
            begun,
            BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            },
            "{position}"
        );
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
        self.tick();
        let req = FailStepRequest {
            lease: self.lease(),
            position,
            code: Some(code.into()),
            message: format!("{code} at step {position}"),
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

    /// The run's journal as `cx` reads it: every page, following `next`.
    async fn journal_as(&self, cx: &Call, run_id: String) -> Result<Vec<JournalEntry>, OpError> {
        let (mut entries, mut cursor) = (Vec::new(), None);
        loop {
            let req = GetRunJournalRequest {
                run_id: run_id.clone(),
                cursor,
                ..GetRunJournalRequest::default()
            };
            let page = self.ops().get_run_journal(cx, req).await?;
            entries.extend(page.entries);
            match page.next {
                Some(next) => cursor = Some(next),
                None => return Ok(entries),
            }
        }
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
    /// Steps the clock to when the run is due.
    fn come_due(&mut self) {
        let due = self.due.expect("a due time");
        self.clock
            .step(due.as_millis() - self.clock.now().as_millis());
    }
}

#[given("a fresh engine")]
async fn fresh(w: &mut ForkWorld) {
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
async fn charge(w: &mut ForkWorld) {
    // The operator puts it, once the Background has made the operator.
    w.operator = Some(w.create(&[Scope::Read, Scope::Write]).await);
    w.put("charge").await;
}

#[given(regex = r#"^an executor with scope "execute"$"#)]
async fn executor(w: &mut ForkWorld) {
    w.executor = Some(w.create(&[Scope::Execute]).await);
}

#[given(regex = r#"^an operator with scopes "read" and "write"$"#)]
fn operator(w: &mut ForkWorld) {
    assert!(w.operator.is_some(), "the operator put \"charge\"");
}

#[path = "fork.rs"]
mod fork;
