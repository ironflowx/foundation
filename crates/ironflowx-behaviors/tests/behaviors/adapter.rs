//! What the steps of `events.feature` and `tenancy.feature` call: an engine in the test's process,
//! or the proto client against an `ironflowx-doors` router over one, served on a loopback socket.

use std::path::Path;
use std::sync::Arc;

use cucumber::gherkin::Scenario;
use ironflowx_cell::HostClock;
use ironflowx_core::{Clock, Timestamp};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_operations::Engine;
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, Client, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, CreatedKey, EmitBatchRequest,
    EmitBatchResponse, EmitRequest, EmitResponse, Environment, Event, EventPage, FailRunRequest,
    FailRunResponse, FailStepRequest, FailStepResponse, Function, FunctionPage, GetEventRequest,
    GetFunctionRequest, GetRunRequest, HeartbeatRequest, HeartbeatResponse, KeyPage,
    ListEnvironmentsRequest, ListEventsRequest, ListFunctionsRequest, ListKeysRequest,
    ListRunsRequest, OpError, Operations, PutFunctionRequest, PutFunctionResponse,
    ReleaseRunRequest, RevokeKeyRequest, Run, RunEnd, RunPage, StartRunRequest, StartRunResponse,
    Whoami, WhoamiRequest,
};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// How many scenarios run at once through the door, each with an engine and a door of its own.
pub const SERVED: usize = 8;

/// The tag `BEHAVIORS_TAG` names (`@EXE-006`), without its `@`: the run takes only scenarios
/// that carry it, and `ci/stable.sh` runs one scenario so. Empty or unset, every scenario runs.
pub fn tag() -> Option<String> {
    let tag = std::env::var("BEHAVIORS_TAG").ok()?;
    let tag = tag.trim_start_matches('@');
    (!tag.is_empty()).then(|| tag.to_owned())
}

/// Whether a scenario runs: one with the tag, if there is one, and through the door, not one
/// tagged `@local`.
pub fn selected(scenario: &Scenario, remote: bool) -> bool {
    let has = |name: &str| scenario.tags.iter().any(|t| t == name);
    tag().is_none_or(|tag| has(&tag)) && !(remote && has("local"))
}

pub enum Adapter {
    Engine(Engine),
    Door(Box<Remote>),
}

pub struct Remote {
    client: Client,
    slot: Arc<Slot<Engine, Open>>,
    engine: Arc<Engine>,
    server: JoinHandle<()>,
}

/// The door's `/ready`, which no step asks.
pub struct Open;

impl Readiness for Open {
    async fn ready(&self) -> Result<(), WaitingOn> {
        Ok(())
    }
}

impl Adapter {
    /// Opens a fresh engine on `data_dir`, on the machine's clock as a host's is, and serves it
    /// through the door: the adapter, and the bootstrap key.
    pub async fn served(data_dir: &Path) -> (Self, String) {
        Self::served_on(data_dir, HostClock).await
    }

    /// As [`Self::served`], on `clock`.
    pub async fn served_on(
        data_dir: &Path,
        clock: impl Clock + Clone + Send + Sync + 'static,
    ) -> (Self, String) {
        let opened = Engine::open(data_dir, clock, None).await.unwrap();
        let key = opened.minted.expect("a fresh engine mints a key");
        let engine = Arc::new(opened.engine);
        let slot = Arc::new(Slot::starting());
        slot.open(engine.clone(), Open);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(slot.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let remote = Remote {
            client: Client::new(&format!("http://{addr}")).unwrap(),
            slot,
            engine,
            server,
        };
        (Self::Door(Box::new(remote)), key.expose().to_owned())
    }

    /// `close`, not a drop, of an engine: dropping joins the writer thread on the runtime.
    pub async fn close(self) {
        match self {
            Self::Engine(engine) => engine.close().await,
            Self::Door(remote) => {
                let Remote {
                    client,
                    slot,
                    engine,
                    server,
                } = *remote;
                drop(client);
                server.abort();
                // The slot lets go of its engine; no call is in flight once a scenario ends.
                slot.close();
                let engine = Arc::try_unwrap(engine)
                    .ok()
                    .expect("only the test holds the engine");
                engine.close().await;
            }
        }
    }
}

macro_rules! either {
    ($($name:ident($request:ty) -> $answer:ty;)*) => {
        impl Operations for Adapter {
            $(async fn $name(&self, cx: &Call, req: $request) -> Result<$answer, OpError> {
                match self {
                    Self::Engine(engine) => engine.$name(cx, req).await,
                    Self::Door(remote) => remote.client.$name(cx, req).await,
                }
            })*
        }
    };
}

either! {
    emit(EmitRequest) -> EmitResponse;
    emit_batch(EmitBatchRequest) -> EmitBatchResponse;
    get_event(GetEventRequest) -> Event;
    list_events(ListEventsRequest) -> EventPage;
    whoami(WhoamiRequest) -> Whoami;
    list_environments(ListEnvironmentsRequest) -> Vec<Environment>;
    create_key(CreateKeyRequest) -> CreatedKey;
    list_keys(ListKeysRequest) -> KeyPage;
    revoke_key(RevokeKeyRequest) -> ();
    put_function(PutFunctionRequest) -> PutFunctionResponse;
    get_function(GetFunctionRequest) -> Function;
    list_functions(ListFunctionsRequest) -> FunctionPage;
    start_run(StartRunRequest) -> StartRunResponse;
    get_run(GetRunRequest) -> Run;
    list_runs(ListRunsRequest) -> RunPage;
    claim_run(ClaimRunRequest) -> Option<Claim>;
    begin_step(BeginStepRequest) -> BeginStepResponse;
    complete_step(CompleteStepRequest) -> CompleteStepResponse;
    fail_step(FailStepRequest) -> FailStepResponse;
    complete_run(CompleteRunRequest) -> RunEnd;
    fail_run(FailRunRequest) -> FailRunResponse;
    heartbeat(HeartbeatRequest) -> HeartbeatResponse;
    release_run(ReleaseRunRequest) -> Timestamp;
}
