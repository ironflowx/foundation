//! The Ironflow X engine: one verified way in. Every call is admitted against the control
//! plane (its key parsed, looked up and verified) before its handler reaches the environment's
//! ledger or its key records.
//!
//! [`Engine::open`] opens a data directory, bootstrapping it on first open: the bootstrap key is
//! the seed the host supplies, or a minted one, whose secret it returns once.

#![forbid(unsafe_code)]

mod admission;
mod events;
mod execution;
mod open;
mod recover;
mod timers;

use std::collections::BTreeSet;
use std::fs::File;
use std::future::poll_fn;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use ironflowx_cell::{Changes, Ledger, Outcome, Submission};
use ironflowx_core::{
    Address, Clock, Emitter, EnvRef, ErrorKind, IncarnationToken, ParseError, Scope, Secret,
    SubmitAs, Timestamp,
};
use ironflowx_events::{ItemOutcome, Submission as Events};
use ironflowx_execution::Command;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, CreatedKey, EmitBatchRequest,
    EmitBatchResponse, EmitRequest, EmitResponse, Environment, Event, EventPage, ExplainRunRequest,
    Explanation, FailRunRequest, FailRunResponse, FailStepRequest, FailStepResponse, Function,
    FunctionPage, GetEventRequest, GetFunctionRequest, GetRunJournalRequest, GetRunRequest,
    HeartbeatRequest, HeartbeatResponse, KeyInfo, KeyPage, KeyStatus, ListEnvironmentsRequest,
    ListEventsRequest, ListFunctionsRequest, ListKeysRequest, ListRunsRequest, OpError, Operation,
    Operations, PutFunctionRequest, PutFunctionResponse, RelabelRunRequest, RelabelRunResponse,
    ReleaseRunRequest, RevokeKeyRequest, Run, RunEnd, RunJournal, RunPage, StartRunRequest,
    StartRunResponse, Whoami, WhoamiRequest,
};
use ironflowx_store::{ControlPlane, EnvironmentRecord, KeyChangeError, KeyRow, NewKey};
use tokio::sync::watch;

/// A page of keys when none is asked for, and the most one page holds: one page can show
/// every key the cap allows.
const KEY_PAGE: u32 = 100;
const MAX_KEY_PAGE: u32 = 1_000;
/// The most created keys of an environment that hold a slot at once (TEN-15).
const KEY_CAP: u32 = 1_000;
/// A claim's wait when it names none (D90).
const DEFAULT_WAIT_SECONDS: u32 = 20;
/// The longest a waiting claim goes without reading: how late it sees a clock that was set.
const RECHECK: Duration = Duration::from_secs(5);

use admission::{Authorized, EmbedderGrant};
pub use events::check_emit;
pub use ironflowx_authz::SeedState;
pub use ironflowx_cell::{Fault, HostClock, LedgerState, OpenError};
pub use ironflowx_execution::FireLimit;
pub use ironflowx_store::{RecoverError, StoreError};
pub use open::{EngineError, generate_seed, is_bootstrapped, key_id};
pub use recover::recover_admin_key;
pub use timers::{FireError, Fired};

/// An open data directory: its control plane, its environment's ledger and the root's lock.
///
/// Its operations, `open`, `health` and `close` need a tokio runtime: outside one, they panic at
/// the first step that runs on it, if they are not refused before. Dropping it
/// without `close` blocks until the emit in hand is done and ends queued ones `Unavailable`.
/// Submitted control-plane jobs hold the root until they finish. Async code calls `close`.
pub struct Engine {
    ledger: Ledger,
    control: Arc<ControlPlane>,
    env: EnvRef,
    /// The clock the engine was opened with, which decides key expiry and a claim's read.
    clock: Arc<dyn Clock + Send + Sync>,
    /// Set by `begin_drain`: claims answer `Unavailable`.
    drain: watch::Sender<bool>,
    // Each blocking control-plane job holds a receiver until it leaves the directory.
    control_jobs: watch::Sender<()>,
    // Held by the engine and its blocking control-plane jobs.
    lock: Arc<File>,
}

/// What an open returns.
pub struct Opened {
    pub engine: Engine,
    /// The bootstrap key's secret, returned once: only by an open without a seed that
    /// bootstrapped, or that replaced a key whose secret was lost.
    pub minted: Option<Secret>,
    /// This open finished an earlier one's bootstrap and revoked the key that one minted, whose
    /// secret no open returned.
    pub lost_secret: bool,
    /// Whether the seed the open was given still works: a host should warn of a revoked one.
    /// `None` when it was given none.
    pub seed: Option<SeedState>,
}

/// How an open engine is: each part alone, as it was when [`Engine::health`] read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Health {
    pub control_plane: ControlPlaneState,
    pub ledger: LedgerState,
}

/// Whether the control plane answered a read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlPlaneState {
    Ok,
    /// The read failed. The engine stays open, and a later read may succeed, unless a call has
    /// panicked under the control plane's lock: then none does until the engine is reopened.
    Failed,
}

impl Engine {
    /// Reads the control plane once, then whether the ledger has failed, for the host's readiness.
    /// Not an operation: it takes no key, and reads no key record and no event (TEN-1).
    ///
    /// It waits for the control plane's lock, which a key change waiting for another process's
    /// write lock holds for seconds. It has no deadline: a host that needs one sets it.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub async fn health(&self) -> Health {
        let (control, env) = (self.control.clone(), self.env);
        let read = self.blocking(move || control.environment(&env)).await;
        Health {
            control_plane: match read {
                Ok(_) => ControlPlaneState::Ok,
                Err(_) => ControlPlaneState::Failed,
            },
            ledger: self.ledger.state(),
        }
    }

    /// Resolves once, when the ledger fails, with a call in flight or none; at once if it has
    /// failed already. The engine stays open: the host closes it and opens it again. Not an
    /// operation: it takes no key (TEN-1).
    ///
    /// A close is no fault. What is pending when [`Engine::close`] begins resolves only if the
    /// ledger fails before `close` returns, as by the fold it finishes; after that it stays pending
    /// for good, so a host stops waiting for it once it has closed the engine. The same for a drop.
    pub fn faulted(&self) -> impl Future<Output = Fault> + Send + 'static + use<> {
        self.ledger.faulted()
    }

    /// Closes the ledger and waits for submitted control-plane work before releasing the root.
    /// Then it closes the control plane's connection, which can checkpoint and sync its WAL, and
    /// releases the root, in that order, on one of the runtime's blocking threads: the task that
    /// awaits close yields while they finish. If the runtime has shut down by then, they finish on
    /// the thread that awaits close. What [`Engine::faulted`] gave stays pending unless the ledger
    /// has failed or does before this returns.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime, or on one that has shut down before the close starts: the engine
    /// is dropped then, its ledger's queue already ended. If a part of the engine panics as it
    /// drops, its clock for example, the parts after it drop, then the panic reaches the caller.
    pub async fn close(self) {
        self.close_with_state().await;
    }

    /// Closes as [`Self::close`] does and returns the ledger state at the start of close.
    ///
    /// The ledger orders this start with fault publication. A later fault still resolves
    /// [`Self::faulted`] while the engine is closing.
    ///
    /// # Panics
    ///
    /// As [`Self::close`].
    pub async fn close_with_state(self) -> LedgerState {
        // The other fields stay in `self` until both waits end: a close dropped part way, or a
        // panic, drops them in their order, the control plane before the root's lock.
        let at_start = self.ledger.close_with_state().await;
        self.control_jobs.closed().await;
        // The rest drops in the same order, but off the runtime.
        let rest = (
            self.control,
            self.clock,
            self.drain,
            self.control_jobs,
            self.lock,
        );
        if let Err(e) = tokio::task::spawn_blocking(move || drop(rest)).await
            && let Ok(panic) = e.try_into_panic()
        {
            std::panic::resume_unwind(panic);
        }
        // Otherwise the runtime has shut down, and has dropped the rest before it answered.
        at_start
    }

    /// A call for the embedding process itself, attributed `embedder:<name>`: admitted as admin
    /// by this engine, and by a later one on the same directory, with no key, so an embedder
    /// stores no secret to stay in across restarts (D121). It reaches no other environment or
    /// incarnation (a copy of the directory is the same environment and incarnation, for a key as
    /// for this call), and no door can carry it: the wire has no field for it.
    ///
    /// # Errors
    ///
    /// If [`SubmitAs::embedder`] refuses `name`: empty, over [`limits::MAX_EMBEDDER_NAME_BYTES`]
    /// bytes, holding a control, format or line or paragraph separator character, or the name
    /// reserved for the engine's own maker, [`SubmitAs::engine`] (D165).
    ///
    /// [`limits::MAX_EMBEDDER_NAME_BYTES`]: ironflowx_core::limits::MAX_EMBEDDER_NAME_BYTES
    pub fn embedder_call(&self, name: &str) -> Result<Call, ParseError> {
        let by = SubmitAs::embedder(name)?;
        Ok(Call::with_grant(EmbedderGrant { by, env: self.env }))
    }

    /// Ends claims, for good, so that no claim's 20 s wait holds a stop up: the host calls it first
    /// as it stops (its Stop, step 1). A new claim admitted after it answers `Unavailable` with no
    /// read. A waiting claim samples the drain before each read and considers any claimable run
    /// first. If it finds none, it answers `Unavailable` after a read whose sample saw the drain.
    /// A drain that starts after the sample can cause another read. A claim returns any run the
    /// writer gives it. If the writer gives it no run, it continues the wait checks with the
    /// same pre-read sample. At the drain check, a drain already sampled ends the claim as
    /// `Unavailable`. A drain first seen after the sample causes another read. A busy blocking
    /// pool or a fold holding the read store can stretch a read.
    /// A waiting `GetRun` answers at once, with the run as a read made after the drain was seen
    /// found it (D186). Not an operation: it takes no key (TEN-1). Every other operation is served
    /// as before.
    pub fn begin_drain(&self) {
        self.drain.send_replace(true);
    }

    /// The ledger, reached only with a proof of admission (TEN-1).
    fn ledger(&self, _: &Authorized) -> &Ledger {
        &self.ledger
    }

    /// The engine's one way to submit: attributed to the admitted call's key or embedder (TEN-6).
    /// The hint of an `Unknown` is `if_unknown`.
    async fn submit(
        &self,
        a: &Authorized,
        sub: Submission,
        if_unknown: &str,
    ) -> Result<Outcome, OpError> {
        let by = a.submit_as();
        let committed = self.ledger(a).submit(sub, by).await;
        Ok(committed
            .map_err(|e| events::submit_error(e, if_unknown))?
            .outcome)
    }

    /// An emit or a batch, submitted: one outcome per item.
    async fn emits(
        &self,
        a: &Authorized,
        sub: Events,
        if_unknown: &str,
    ) -> Result<Vec<ItemOutcome>, OpError> {
        match self.submit(a, Submission::Events(sub), if_unknown).await? {
            Outcome::Events(items) => Ok(items),
            Outcome::Execution(o) => unreachable!("events answer as event rules do: {o:?}"),
        }
    }

    /// A command of `op`, admitted and submitted: execution rules' outcome.
    async fn execute(
        &self,
        cx: &Call,
        op: Operation,
        cmd: Command,
        if_unknown: &str,
    ) -> Result<ironflowx_execution::Outcome, OpError> {
        let a = self.admit(cx, op).await?;
        let outcome = self
            .submit(&a, Submission::Execution(cmd), if_unknown)
            .await?;
        Ok(execution::outcome(outcome))
    }

    /// The key records, reached only with a proof of admission (TEN-1).
    fn keys(&self, _: &Authorized) -> Arc<ControlPlane> {
        self.control.clone()
    }

    async fn environment(&self, a: &Authorized) -> Result<EnvironmentRecord, OpError> {
        let keys = self.keys(a);
        let env = a.env();
        self.blocking(move || keys.environment(&env)).await
    }
}

impl Operations for Engine {
    /// The calling key, as it sees itself. Any valid key may ask, and an embedder, which holds
    /// every scope, no key and no expiry.
    ///
    /// # Errors
    ///
    /// `Unauthenticated` for a missing or invalid key, whether or not its expiry could be
    /// recorded; `Unavailable` if the control plane fails otherwise.
    async fn whoami(&self, cx: &Call, _req: WhoamiRequest) -> Result<Whoami, OpError> {
        let a = self.admit(cx, Operation::Whoami).await?;
        let record = self.environment(&a).await?;
        Ok(Whoami {
            key_id: a.key_id(),
            scopes: a.scopes(),
            environment: address(&record),
            expires_at: a.expires_at(),
        })
    }

    /// The environments the calling key reaches: only its own.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `read`.
    async fn list_environments(
        &self,
        cx: &Call,
        _req: ListEnvironmentsRequest,
    ) -> Result<Vec<Environment>, OpError> {
        let a = self.admit(cx, Operation::ListEnvironments).await?;
        let record = self.environment(&a).await?;
        Ok(vec![Environment {
            env: record.env,
            address: address(&record),
            name: record.name,
            project_id: record.project_id,
            created_at: record.created_at,
        }])
    }

    /// Emits one event, attributed to the calling key, or to the embedder of an embedder's call.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `write`; as the ledger refuses the event;
    /// `Unknown` if the append's outcome is unknown; `Unavailable` if the ledger failed.
    async fn emit(&self, cx: &Call, req: EmitRequest) -> Result<EmitResponse, OpError> {
        let a = self.admit(cx, Operation::Emit).await?;
        let if_unknown = events::if_unknown(&req);
        let sub = Events::Emit(events::emit(req));
        let outcomes = self.emits(&a, sub, if_unknown).await?;
        let [outcome] = <[_; 1]>::try_from(outcomes).expect("one outcome per emit");
        events::response(outcome)
    }

    /// Emits a batch, every event attributed to the calling key, or to the embedder of an
    /// embedder's call; one result per item, in order.
    ///
    /// # Errors
    ///
    /// As [`Engine::emit`].
    async fn emit_batch(
        &self,
        cx: &Call,
        req: EmitBatchRequest,
    ) -> Result<EmitBatchResponse, OpError> {
        let a = self.admit(cx, Operation::EmitBatch).await?;
        let sub = Events::Batch(req.items.into_iter().map(events::emit).collect());
        let outcomes = self.emits(&a, sub, events::BATCH_IF_UNKNOWN).await?;
        Ok(EmitBatchResponse {
            items: outcomes.into_iter().map(events::response).collect(),
        })
    }

    /// Reads one event of the key's environment by ID.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `read`; `NotFound` for an unknown
    /// ID or idempotency key; `Unavailable` if the ledger failed.
    async fn get_event(&self, cx: &Call, req: GetEventRequest) -> Result<Event, OpError> {
        let a = self.admit(cx, Operation::GetEvent).await?;
        let ledger = self.ledger(&a);
        let result = match req {
            GetEventRequest::EventId(id) => ledger.get_event(&id).await,
            GetEventRequest::IdempotencyKey(key) => ledger.get_event_by_key(&key).await,
        };
        result.map(events::event).map_err(events::read_error)
    }

    /// Lists a page of the key's environment's events, newest first, optionally by exact name.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `read`; `Invalid` for a bad cursor;
    /// `Unavailable` if the ledger failed.
    async fn list_events(&self, cx: &Call, req: ListEventsRequest) -> Result<EventPage, OpError> {
        let a = self.admit(cx, Operation::ListEvents).await?;
        let page = self
            .ledger(&a)
            .list_events(req.limit, req.cursor.as_deref(), req.name.as_deref())
            .await
            .map_err(events::read_error)?;
        Ok(EventPage {
            events: page.events.into_iter().map(events::event).collect(),
            next: page.next,
        })
    }

    /// Creates a key in the calling key's environment, holding no scope the caller lacks and
    /// outliving it in no way; the answer holds the key's secret, returned only here.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `admin`; `Invalid` for a request
    /// beyond the caller, an expiry not after now, or a bad or missing required label;
    /// `Conflict` if a guarded label is held by an unrevoked key without a recorded expiry;
    /// `ResourceExhausted` while
    /// 1,000 created keys hold a slot: not revoked, and no expiry recorded; `Unauthenticated` if
    /// the caller was revoked or expired before the key was stored. An `Unavailable` of the store
    /// itself says in its hint to list the keys before a retry, and again after a reopen: the key
    /// may be stored (D48).
    ///
    /// # Panics
    ///
    /// If the OS random source fails.
    async fn create_key(&self, cx: &Call, req: CreateKeyRequest) -> Result<CreatedKey, OpError> {
        let a = self.admit(cx, Operation::CreateKey).await?;
        let creator = Emitter::from(a.submit_as());
        let scopes = if req.scopes.is_empty() {
            BTreeSet::from([Scope::Read])
        } else {
            req.scopes
        };
        let (id, key, digest) = open::new_key();
        #[cfg(feature = "__fault-points")]
        ironflowx_core::tell_key(self.env, id, Some(&key));
        let new = NewKey {
            id,
            digest,
            scopes,
            label: req.label,
            expires_at: req.expires_at,
            if_label_absent: req.if_label_absent,
        };
        let (keys, env, clock) = (self.keys(&a), self.env, self.clock.clone());
        let row = self
            .key_change(move || keys.insert_key(&env, new, &creator, &*clock, KEY_CAP))
            .await
            .map_err(|e| match e.kind {
                // Its commit may be unsettled (D48), and a retry would make a second key.
                ErrorKind::Unavailable => OpError {
                    hint: Some(
                        "the key may be stored: list the keys before the retry, and again after \
                         the engine reopens; revoke the one no holder has"
                            .into(),
                    ),
                    ..e
                },
                _ => e,
            })?;
        let info = key_info(row, self.clock.now());
        Ok(CreatedKey { key, info })
    }

    /// A page of the calling key's environment's keys, newest first, never a secret.
    /// If a label is supplied, only exact matches are paged.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `admin`; `Invalid` for a cursor that
    /// does not decode or names another incarnation.
    async fn list_keys(&self, cx: &Call, req: ListKeysRequest) -> Result<KeyPage, OpError> {
        let a = self.admit(cx, Operation::ListKeys).await?;
        let token = self.env.token();
        let before = req
            .cursor
            .map(|c| {
                decode_cursor(&c, token).ok_or_else(|| OpError {
                    reason: None,
                    kind: ErrorKind::Invalid,
                    message: "invalid cursor".into(),
                    hint: None,
                })
            })
            .transpose()?;
        let limit = req.limit.map_or(KEY_PAGE, |l| l.get().min(MAX_KEY_PAGE));
        let (keys, env) = (self.keys(&a), self.env);
        // One more than the page, so a full last page carries no cursor.
        let mut rows = self
            .blocking(move || keys.list_keys(&env, before, limit + 1, req.label.as_deref()))
            .await?;
        let limit = limit as usize;
        let next = (rows.len() > limit).then(|| {
            rows.truncate(limit);
            format!("{token}.{}", rows[limit - 1].seq)
        });
        let now = self.clock.now();
        Ok(KeyPage {
            keys: rows.into_iter().map(|row| key_info(row, now)).collect(),
            next,
        })
    }

    /// Revokes a key of the calling key's environment; the row stays (D35). Revoking a revoked
    /// key succeeds.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `admin`; `NotFound` "key not found"
    /// for an ID that does not parse or names no key here; `Unauthenticated` if the calling key
    /// was revoked or expired before the revoke's transaction.
    async fn revoke_key(&self, cx: &Call, req: RevokeKeyRequest) -> Result<(), OpError> {
        let a = self.admit(cx, Operation::RevokeKey).await?;
        let id = req.key_id.parse().map_err(|_| key_not_found())?;
        let by = Emitter::from(a.submit_as());
        let (keys, env, clock) = (self.keys(&a), self.env, self.clock.clone());
        self.key_change(move || keys.revoke_key(&env, id, &by, &*clock))
            .await
    }

    /// Puts a function's definition, attributed to the calling key; one identical to the current
    /// one appends nothing and answers `changed: false`.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `write`; `Invalid` for a definition
    /// outside execution rules; `Unknown` if the append's outcome is unknown; `Unavailable` if the
    /// ledger failed.
    async fn put_function(
        &self,
        cx: &Call,
        req: PutFunctionRequest,
    ) -> Result<PutFunctionResponse, OpError> {
        let cmd = execution::put(req);
        let op = Operation::PutFunction;
        let outcome = self.execute(cx, op, cmd, execution::PUT_IF_UNKNOWN).await?;
        Ok(execution::put_answer(outcome))
    }

    /// Reads one function of the key's environment by name.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `read`; `NotFound` for an unknown name;
    /// `Unavailable` if the ledger failed.
    async fn get_function(&self, cx: &Call, req: GetFunctionRequest) -> Result<Function, OpError> {
        let a = self.admit(cx, Operation::GetFunction).await?;
        self.ledger(&a)
            .get_function(&req.name)
            .await
            .map(execution::function)
            .map_err(events::read_error)
    }

    /// Lists a page of the key's environment's functions, by name.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `read`; `Invalid` for a bad cursor;
    /// `Unavailable` if the ledger failed.
    async fn list_functions(
        &self,
        cx: &Call,
        req: ListFunctionsRequest,
    ) -> Result<FunctionPage, OpError> {
        let a = self.admit(cx, Operation::ListFunctions).await?;
        let page = self
            .ledger(&a)
            .list_functions(req.limit, req.cursor.as_deref())
            .await
            .map_err(events::read_error)?;
        Ok(FunctionPage {
            functions: page
                .functions
                .into_iter()
                .map(execution::function)
                .collect(),
            next: page.next,
        })
    }

    /// Queues a new run with the source's input and its recorded steps before the fork point.
    ///
    /// # Errors
    ///
    /// An unknown source returns `NotFound`. An invalid code label or key, an out-of-range fork
    /// point, or an earlier step without an outcome returns `Invalid`. A key that started or
    /// forked a run of another function returns `Conflict`; one of the source's function
    /// appends nothing and answers that run, `duplicate: true`.
    async fn fork_run(
        &self,
        cx: &Call,
        req: ironflowx_proto::ForkRunRequest,
    ) -> Result<ironflowx_proto::ForkRunResponse, OpError> {
        let if_unknown = match req.idempotency_key {
            Some(_) => execution::FORK_KEYED_IF_UNKNOWN,
            None => execution::FORK_IF_UNKNOWN,
        };
        let cmd = ironflowx_execution::Command::Fork {
            run_id: req.run_id,
            from_step: req.from_step,
            code: req.code,
            idempotency_key: req.idempotency_key,
        };
        let outcome = self
            .execute(cx, Operation::ForkRun, cmd, if_unknown)
            .await?;
        Ok(execution::start_answer(outcome))
    }

    /// Starts a run of a function, attributed to the calling key: queued, due at once, with the
    /// function's code label and the input sent, `null` when none was. A start with an
    /// idempotency key that started or forked a run of the same function appends nothing and
    /// answers that run, `duplicate: true`.
    ///
    /// # Errors
    ///
    /// As [`Engine::put_function`]; `Invalid` for an input or a key outside execution rules;
    /// `NotFound` for an unknown function; `Conflict` for a key that started a run of another
    /// function.
    async fn start_run(
        &self,
        cx: &Call,
        req: StartRunRequest,
    ) -> Result<StartRunResponse, OpError> {
        let if_unknown = match req.idempotency_key {
            Some(_) => execution::START_KEYED_IF_UNKNOWN,
            None => execution::START_IF_UNKNOWN,
        };
        let cmd = execution::start(req);
        let op = Operation::StartRun;
        let outcome = self.execute(cx, op, cmd, if_unknown).await?;
        Ok(execution::start_answer(outcome))
    }

    /// Reads one run of the key's environment by ID. With `wait_seconds`, it waits up to that long
    /// by a monotonic clock for the run's journal length to differ from `seen_journal_length`: it
    /// reads, admits the key again, and while the length is the one seen, waits for the first of a
    /// commit, the end of the wait or [`Engine::begin_drain`], then reads again. Whichever ends
    /// the wait, it answers the run as its last read found it, a read made once the end was seen,
    /// and it appends nothing (D186).
    ///
    /// # Errors
    ///
    /// As [`Engine::get_function`], of a run ID, at the first admission or a later one; `Invalid`
    /// for a wait outside a claim's range, and with reason `wait_without_seen_journal_length` for
    /// one that waits and names no journal length.
    ///
    /// # Panics
    ///
    /// A read that waits, on a runtime without its timer enabled.
    async fn get_run(&self, cx: &Call, req: GetRunRequest) -> Result<Run, OpError> {
        let op = Operation::GetRun;
        let mut a = self.admit(cx, op).await?;
        let wait = ironflowx_execution::run_wait(req.seen_journal_length, req.wait_seconds)
            .map_err(events::refused)?;
        let read = |a: &Authorized| {
            let ledger = self.ledger(a);
            let run_id = &req.run_id;
            async move {
                let run = ledger.get_run(run_id).await;
                run.map(execution::run).map_err(events::read_error)
            }
        };
        let Some(wait) = wait else {
            return read(&a).await;
        };
        let started = tokio::time::Instant::now();
        let limit = Duration::from_secs(wait.seconds.into());
        let mut drain = self.drain.subscribe();
        loop {
            // Seen before the read, so the read that answers an ended wait comes after its end,
            // and a commit before the end is in it.
            let ended = limit <= started.elapsed() || *drain.borrow();
            // Taken before the read, so a fold after its snapshot wakes the wait. A failed ledger
            // wakes it too, and the read then answers `Unavailable`.
            let mut changes = self.ledger(&a).changes();
            let run = read(&a).await;
            // So a key revoked or expired during the wait is not answered the run, nor its read's
            // error.
            a = self.admit(cx, op).await?;
            let run = run?;
            if run.journal_length != wait.seen || ended {
                return Ok(run);
            }
            // Not held while it waits: a run can carry its input and output whole.
            drop(run);
            // A drain or the wait's end found here wakes it at once, for the read that answers.
            let left = limit.saturating_sub(started.elapsed());
            unless_drained(&mut drain, changed_or_slept(&mut changes, left)).await;
        }
    }

    /// Reads a page of a run's journal, or of one step's entries, oldest first. It appends
    /// nothing (OPR-3).
    ///
    /// # Errors
    ///
    /// As [`Engine::get_function`], of a run ID; `Invalid` for a cursor that is not this run's
    /// from this engine, and for a position of 0, with reason `position_out_of_range`.
    async fn get_run_journal(
        &self,
        cx: &Call,
        req: GetRunJournalRequest,
    ) -> Result<RunJournal, OpError> {
        let a = self.admit(cx, Operation::GetRunJournal).await?;
        let cursor = req.cursor.as_deref();
        let page = self
            .ledger(&a)
            .get_run_journal(&req.run_id, req.position, req.limit, cursor)
            .await
            .map_err(events::read_error)?;
        Ok(RunJournal {
            entries: page
                .entries
                .into_iter()
                .map(execution::journal_entry)
                .collect(),
            next: page.next,
        })
    }

    /// Says why a run is where it is, and what would move it, from the read store, the event
    /// clock and this open's time alone (OPR-11). It appends nothing (OPR-3).
    ///
    /// # Errors
    ///
    /// As [`Engine::get_run`].
    async fn explain_run(&self, cx: &Call, req: ExplainRunRequest) -> Result<Explanation, OpError> {
        let a = self.admit(cx, Operation::ExplainRun).await?;
        self.ledger(&a)
            .explain(&req.run_id)
            .await
            .map(|(e, _)| execution::explanation(e))
            .map_err(events::read_error)
    }

    /// Moves a run that has not ended to another code label, attributed to the calling key: a
    /// queued run keeps its due time; a running run's execution ends, with nothing counted, and
    /// the run is queued, due now. Either way it has lost no lease in a row. A run on that label
    /// already appends nothing and answers `changed: false`.
    ///
    /// # Errors
    ///
    /// As [`Engine::put_function`]; `Invalid` for a code label outside a put's rules; `NotFound`
    /// for an unknown run; `Conflict` for a run that has ended (`run_ended`), and with
    /// `if_unheld` for one an execution holds (`run_held`).
    async fn relabel_run(
        &self,
        cx: &Call,
        req: RelabelRunRequest,
    ) -> Result<RelabelRunResponse, OpError> {
        let cmd = execution::relabel(req);
        let op = Operation::RelabelRun;
        let outcome = self
            .execute(cx, op, cmd, execution::RELABEL_IF_UNKNOWN)
            .await?;
        Ok(execution::relabel_answer(outcome))
    }

    /// Lists a page of the key's environment's runs, newest first, without inputs or outputs.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `read`; `Invalid` for a bad cursor or a
    /// code label outside a label's rules; `Unavailable` if the ledger failed.
    async fn list_runs(&self, cx: &Call, req: ListRunsRequest) -> Result<RunPage, OpError> {
        let a = self.admit(cx, Operation::ListRuns).await?;
        let page = self
            .ledger(&a)
            .list_runs(
                execution::run_filter(&req),
                req.limit,
                req.cursor.as_deref(),
            )
            .await
            .map_err(events::read_error)?;
        Ok(RunPage {
            runs: page.runs.into_iter().map(execution::summary).collect(),
            next: page.next,
        })
    }

    /// Claims one due run of the pairs named, under a lease held by the calling key, waiting up to
    /// `wait_seconds` (20 when absent) by a monotonic clock for one to be due (D113). It reads
    /// first and submits only when a run is due, so an idle claim appends nothing; otherwise it
    /// waits for the first of a commit, the earliest due time of its runs, 5 seconds, the end of
    /// the wait, a ledger fault or [`Engine::begin_drain`], then reads again. The key is admitted
    /// again before every submission. When several happen at once, a due run comes first, then a
    /// fault or a drain, then the end of the wait.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`], at the first admission or a later one; `PermissionDenied` without
    /// `execute`; `Invalid` for a request outside execution rules; `Unknown` and `Unavailable` as
    /// [`Engine::put_function`]; `Unavailable` once the engine drains.
    ///
    /// # Panics
    ///
    /// A claim that waits, on a runtime without its timer enabled.
    async fn claim_run(&self, cx: &Call, req: ClaimRunRequest) -> Result<Option<Claim>, OpError> {
        let op = Operation::ClaimRun;
        let mut a = self.admit(cx, op).await?;
        let mut drain = self.drain.subscribe();
        if *drain.borrow() {
            return Err(draining());
        }
        let started = tokio::time::Instant::now();
        // Execution rules check it at the first read.
        let wait = Duration::from_secs(req.wait_seconds.unwrap_or(DEFAULT_WAIT_SECONDS).into());
        let cmd = execution::claim(req);
        loop {
            // A claimable run is considered first. The pre-read samples decide whether an empty
            // read ends the wait or causes another read. The fault check is the read's own.
            // A submission that gets no run uses these same samples (RUN-15, RUN-16).
            let over = started.elapsed() >= wait;
            let drained = *drain.borrow();
            // Taken before the read, so a fold after its snapshot wakes the wait (RUN-16). The read
            // waits for no fold, so no fold holds a drain up (RUN-15).
            let mut changes = self.ledger(&a).changes();
            let due = self
                .ledger(&a)
                .claimable(&cmd, &*self.clock)
                .await
                .map_err(events::read_error)?;
            let mut nap = RECHECK;
            match due {
                Some(Duration::ZERO) => {
                    a = self.admit(cx, op).await?;
                    let sub = Submission::Execution(cmd.clone());
                    let o = self.submit(&a, sub, execution::CLAIM_IF_UNKNOWN).await?;
                    if let Some(claim) = execution::claim_answer(execution::outcome(o)) {
                        return Ok(Some(claim));
                    }
                    // Another claim took it first, or the claim only failed runs that kept losing
                    // their executor: continue the wait checks below.
                }
                Some(until) => nap = nap.min(until),
                None => {}
            }
            if self.ledger(&a).state() == LedgerState::Unavailable {
                continue;
            }
            if *drain.borrow() {
                if drained {
                    return Err(draining());
                }
                continue;
            }
            let left = wait.saturating_sub(started.elapsed());
            if left.is_zero() {
                if over {
                    return Ok(None);
                }
                continue;
            }
            // Read again whichever it was: a due run comes before a drain.
            unless_drained(&mut drain, changed_or_slept(&mut changes, nap.min(left))).await;
        }
    }

    /// Asks about a step of a run the calling key claimed.
    ///
    /// # Errors
    ///
    /// As [`Engine::whoami`]; `PermissionDenied` without `execute`; `Invalid` for a request outside
    /// execution rules; `Unknown` and `Unavailable` as [`Engine::put_function`]; `NotFound` for a
    /// lease that does not parse or names no run; `Conflict` for a lease that is not the run's
    /// current execution, or that another key holds. A drain does not end it.
    async fn begin_step(
        &self,
        cx: &Call,
        req: BeginStepRequest,
    ) -> Result<BeginStepResponse, OpError> {
        let cmd = execution::begin(req);
        let op = Operation::BeginStep;
        let outcome = self
            .execute(cx, op, cmd, execution::LEASE_IF_UNKNOWN)
            .await?;
        Ok(execution::begin_answer(outcome))
    }

    /// Reports a step's output.
    ///
    /// # Errors
    ///
    /// As [`Engine::begin_step`].
    async fn complete_step(
        &self,
        cx: &Call,
        req: CompleteStepRequest,
    ) -> Result<CompleteStepResponse, OpError> {
        let cmd = execution::complete_step(req);
        let op = Operation::CompleteStep;
        let outcome = self
            .execute(cx, op, cmd, execution::LEASE_IF_UNKNOWN)
            .await?;
        Ok(execution::complete_step_answer(outcome))
    }

    /// Completes a run the calling key claimed, with `ironflowx.run.completed` in the same record.
    ///
    /// # Errors
    ///
    /// As [`Engine::begin_step`].
    async fn complete_run(&self, cx: &Call, req: CompleteRunRequest) -> Result<RunEnd, OpError> {
        let cmd = execution::complete(req);
        let op = Operation::CompleteRun;
        let outcome = self
            .execute(cx, op, cmd, execution::LEASE_IF_UNKNOWN)
            .await?;
        Ok(execution::complete_answer(outcome))
    }

    /// Reports a step's failure.
    async fn fail_step(
        &self,
        cx: &Call,
        req: FailStepRequest,
    ) -> Result<FailStepResponse, OpError> {
        let cmd = execution::fail_step(req);
        let outcome = self
            .execute(cx, Operation::FailStep, cmd, execution::LEASE_IF_UNKNOWN)
            .await?;
        Ok(execution::fail_step_answer(outcome))
    }

    /// Reports a run's failure.
    async fn fail_run(&self, cx: &Call, req: FailRunRequest) -> Result<FailRunResponse, OpError> {
        let cmd = execution::fail_run(req);
        let outcome = self
            .execute(cx, Operation::FailRun, cmd, execution::LEASE_IF_UNKNOWN)
            .await?;
        Ok(execution::fail_run_answer(outcome))
    }

    /// Renews the leases named that the calling key holds, in one record; each answers on its own.
    ///
    /// # Errors
    ///
    /// As [`Engine::claim_run`]; a lease's own refusal, as [`Engine::begin_step`]'s, is its result.
    async fn heartbeat(
        &self,
        cx: &Call,
        req: HeartbeatRequest,
    ) -> Result<HeartbeatResponse, OpError> {
        let cmd = execution::heartbeat(req);
        let op = Operation::Heartbeat;
        let outcome = self
            .execute(cx, op, cmd, execution::LEASE_IF_UNKNOWN)
            .await?;
        Ok(execution::heartbeat_answer(outcome))
    }

    /// Gives a run the calling key claimed back, due now, counting nothing.
    ///
    /// # Errors
    ///
    /// As [`Engine::begin_step`].
    async fn release_run(&self, cx: &Call, req: ReleaseRunRequest) -> Result<Timestamp, OpError> {
        let cmd = execution::release(req);
        let op = Operation::ReleaseRun;
        let outcome = self
            .execute(cx, op, cmd, execution::LEASE_IF_UNKNOWN)
            .await?;
        Ok(execution::release_answer(outcome))
    }
}

/// What is listed about a key, its status by the clock and its recorded expiry
/// (architecture.md, "Keys").
fn key_info(row: KeyRow, now: Timestamp) -> KeyInfo {
    let r = row.record;
    let status = if r.revoked_at.is_some() {
        KeyStatus::Revoked
    } else if r.expired(now) {
        KeyStatus::Expired
    } else {
        KeyStatus::Active
    };
    KeyInfo {
        key_id: r.id,
        label: row.label,
        scopes: r.scopes,
        origin: row.origin,
        created_by: row.created_by,
        created_at: row.created_at,
        expires_at: r.expires_at,
        status,
    }
}

/// A key cursor is `<incarnation token>.<last seq returned>`, as event cursors are: an
/// encoding, not a signature. Only the form this module writes decodes.
fn decode_cursor(cursor: &str, token: IncarnationToken) -> Option<u64> {
    let seq: u64 = cursor.rsplit_once('.')?.1.parse().ok()?;
    // Checks the token, and that there is no sign and no leading zero; a seq is an SQLite rowid.
    (cursor == format!("{token}.{seq}") && i64::try_from(seq).is_ok()).then_some(seq)
}

fn key_not_found() -> OpError {
    OpError {
        reason: None,
        kind: ErrorKind::NotFound,
        message: "key not found".into(),
        hint: None,
    }
}

fn address(record: &EnvironmentRecord) -> Address {
    Address::new(&record.project_name, &record.name)
}

impl Engine {
    /// Runs a key change off the runtime and answers its refusal.
    async fn key_change<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> Result<T, KeyChangeError> + Send + 'static,
    ) -> Result<T, OpError> {
        self.control_job(f)
            .await
            .map_err(|_| unavailable())?
            .map_err(|e| match e {
                KeyChangeError::Caller => admission::unauthenticated("invalid API key", None),
                KeyChangeError::Refused(why) => OpError {
                    reason: None,
                    kind: ErrorKind::Invalid,
                    message: why.to_string(),
                    hint: None,
                },
                KeyChangeError::LabelRequired => OpError {
                    reason: None,
                    kind: ErrorKind::Invalid,
                    message: e.to_string(),
                    hint: None,
                },
                KeyChangeError::LabelHeld => OpError {
                    reason: None,
                    kind: ErrorKind::Conflict,
                    message: e.to_string(),
                    hint: Some("list keys by label and revoke any key whose secret is lost".into()),
                },
                KeyChangeError::Full => OpError {
                    reason: None,
                    kind: ErrorKind::ResourceExhausted,
                    message: "key limit reached".into(),
                    hint: Some("revoke keys, expired ones first".into()),
                },
                KeyChangeError::NotFound => key_not_found(),
                KeyChangeError::Store(_) => unavailable(),
            })
    }

    /// Runs a control-plane read, or admission's `record_expiry`, off the runtime; any failure is
    /// `Unavailable`.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, OpError> {
        match self.control_job(f).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) | Err(_) => Err(unavailable()),
        }
    }

    /// A job can outlive its call if the caller drops its future, including at an HTTP drain
    /// deadline. Keep the root locked for the job and let close wait for it. Drop the lock
    /// before the receiver wakes close, which releases the engine's own reference.
    async fn control_job<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        let active = (self.lock.clone(), self.control_jobs.subscribe());
        tokio::task::spawn_blocking(move || {
            let _active = active;
            f()
        })
        .await
    }
}

/// Resolves at the first of a commit `changes` tells of, a ledger fault among them, and `nap`.
async fn changed_or_slept(changes: &mut Changes, nap: Duration) {
    let mut woken = pin!(changes.changed());
    let mut slept = pin!(tokio::time::sleep(nap));
    poll_fn(|cx| {
        if woken.as_mut().poll(cx).is_ready() || slept.as_mut().poll(cx).is_ready() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// `f`'s output, or `None` once the engine drains while `f` is pending.
async fn unless_drained<T>(
    drain: &mut watch::Receiver<bool>,
    f: impl Future<Output = T>,
) -> Option<T> {
    let mut f = pin!(f);
    let mut drained = pin!(drain.wait_for(|d| *d));
    poll_fn(|cx| {
        if let Poll::Ready(t) = f.as_mut().poll(cx) {
            return Poll::Ready(Some(t));
        }
        match drained.as_mut().poll(cx) {
            Poll::Ready(_) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

fn draining() -> OpError {
    OpError {
        reason: Some(OpError::ENGINE_STOPPING.into()),
        kind: ErrorKind::Unavailable,
        message: "the engine is stopping".into(),
        hint: Some("claim again once the engine is back".into()),
    }
}

fn unavailable() -> OpError {
    OpError {
        reason: None,
        kind: ErrorKind::Unavailable,
        message: "the control plane is unavailable".into(),
        hint: Some("retry at once".into()),
    }
}
