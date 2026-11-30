//! Readiness, access logging and graceful shutdown for a host with an embedded engine.
//!
//! A host opens its engine, binds a TCP listener and adds any application routes before
//! handing them to [`serve`]. [`EngineReadiness`] and [`Logged`] also work independently
//! for a host that runs its own transport.

#![forbid(unsafe_code)]

use std::future::Future;
use std::io;
use std::net::TcpListener;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{Router, serve::Listener};
use hyper::rt::Executor;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::service::TowerToHyperService;
use ironflowx_core::Timestamp;
use ironflowx_doors::{Readiness, Slot, WaitingOn, probe_routes, rpc_routes};
use ironflowx_operations::{ControlPlaneState, Engine, LedgerState};
use ironflowx_proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, CreateKeyRequest, CreatedKey, EmitBatchRequest,
    EmitBatchResponse, EmitRequest, EmitResponse, Environment, Event, EventPage, FailRunRequest,
    FailRunResponse, FailStepRequest, FailStepResponse, Function, FunctionPage, GetEventRequest,
    GetFunctionRequest, GetRunRequest, HeartbeatRequest, HeartbeatResponse, KeyPage,
    ListEnvironmentsRequest, ListEventsRequest, ListFunctionsRequest, ListKeysRequest,
    ListRunsRequest, OpError, Operation, Operations, PutFunctionRequest, PutFunctionResponse,
    ReleaseRunRequest, RevokeKeyRequest, Run, RunEnd, RunPage, StartRunRequest, StartRunResponse,
    Whoami, WhoamiRequest,
};
use tokio::net::{TcpListener as AsyncListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Reads an engine's health for the HTTP door's readiness probe.
pub struct EngineReadiness(Arc<Engine>);

impl EngineReadiness {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self(engine)
    }
}

impl Readiness for EngineReadiness {
    async fn ready(&self) -> Result<(), WaitingOn> {
        let health = self.0.health().await;
        match (health.control_plane, health.ledger) {
            (ControlPlaneState::Failed, _) => Err(WaitingOn::ControlPlane),
            (ControlPlaneState::Ok, LedgerState::Unavailable) => Err(WaitingOn::Ledger),
            (ControlPlaneState::Ok, LedgerState::Open) => Ok(()),
        }
    }
}

/// Records one INFO tracing event for each operation, including errors and cancellation.
/// The event has the RPC name, outcome and duration in milliseconds. It carries no credentials,
/// request or response data, or error text. The host installs the subscriber.
pub struct Logged<O>(Arc<O>);

impl<O: Operations> Logged<O> {
    pub fn new(operations: Arc<O>) -> Self {
        Self(operations)
    }
}

struct AccessLog {
    operation: Operation,
    outcome: &'static str,
    started: Instant,
}

impl Drop for AccessLog {
    fn drop(&mut self) {
        tracing::info!(
            operation = self.operation.rpc(),
            outcome = self.outcome,
            duration_ms = self.started.elapsed().as_secs_f64() * 1000.0,
            "call"
        );
    }
}

macro_rules! logged_operations {
    ($($method:ident $operation:ident: $request:ty => $response:ty),+ $(,)?) => {
        impl<O: Operations> Operations for Logged<O> {
            $(
                fn $method(
                    &self,
                    call: &Call,
                    request: $request,
                ) -> impl Future<Output = Result<$response, OpError>> + Send {
                    let log = AccessLog {
                        operation: Operation::$operation,
                        outcome: "cancelled",
                        started: Instant::now(),
                    };
                    async move {
                        let mut log = log;
                        let answer = self.0.$method(call, request).await;
                        log.outcome = match &answer {
                            Ok(_) => "ok",
                            Err(error) => error.kind.as_str(),
                        };
                        answer
                    }
                }
            )+
        }

        // Rust checks the trait signatures, but two operations can have the same signature.
        #[cfg(test)]
        #[test]
        fn rpc_names_match_their_logged_methods() {
            use heck::ToUpperCamelCase;
            $(
                assert_eq!(
                    Operation::$operation.rpc().rsplit_once('/').unwrap().1,
                    stringify!($method).to_upper_camel_case(),
                );
            )+
        }
    };
}

logged_operations! {
    emit Emit: EmitRequest => EmitResponse,
    emit_batch EmitBatch: EmitBatchRequest => EmitBatchResponse,
    get_event GetEvent: GetEventRequest => Event,
    list_events ListEvents: ListEventsRequest => EventPage,
    whoami Whoami: WhoamiRequest => Whoami,
    list_environments ListEnvironments: ListEnvironmentsRequest => Vec<Environment>,
    create_key CreateKey: CreateKeyRequest => CreatedKey,
    list_keys ListKeys: ListKeysRequest => KeyPage,
    revoke_key RevokeKey: RevokeKeyRequest => (),
    put_function PutFunction: PutFunctionRequest => PutFunctionResponse,
    get_function GetFunction: GetFunctionRequest => Function,
    list_functions ListFunctions: ListFunctionsRequest => FunctionPage,
    start_run StartRun: StartRunRequest => StartRunResponse,
    get_run GetRun: GetRunRequest => Run,
    list_runs ListRuns: ListRunsRequest => RunPage,
    claim_run ClaimRun: ClaimRunRequest => Option<Claim>,
    begin_step BeginStep: BeginStepRequest => BeginStepResponse,
    complete_step CompleteStep: CompleteStepRequest => CompleteStepResponse,
    fail_step FailStep: FailStepRequest => FailStepResponse,
    complete_run CompleteRun: CompleteRunRequest => RunEnd,
    fail_run FailRun: FailRunRequest => FailRunResponse,
    heartbeat Heartbeat: HeartbeatRequest => HeartbeatResponse,
    release_run ReleaseRun: ReleaseRunRequest => Timestamp,
}

/// Where the HTTP door is mounted in the host's router. Both prefixes default to `/`.
pub struct Mounts<'a> {
    pub rpc: &'a str,
    pub probes: &'a str,
}

impl Default for Mounts<'_> {
    fn default() -> Self {
        Self {
            rpc: "/",
            probes: "/",
        }
    }
}

/// Controls the server and its engine. Dropping the handle also initiates shutdown.
/// Keep the runtime alive until [`Self::close`] returns to wait for the engine to close.
pub struct ServeHandle {
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl ServeHandle {
    /// Requests shutdown. The server ends claim waits, refuses new admissions and stops
    /// accepting connections, then gives in-flight HTTP work the configured grace period.
    pub fn drain(&self) {
        self.stop.cancel();
    }

    /// Requests shutdown and waits for the HTTP server and engine to close.
    /// The HTTP deadline bounds the grace period. Engine close can outlast it when the
    /// ledger or control plane has work to finish. Cancelling this wait leaves shutdown running.
    ///
    /// # Errors
    ///
    /// Returns an error if the server task cannot be joined.
    pub async fn close(mut self) -> io::Result<()> {
        self.drain();
        (&mut self.task).await.map_err(io::Error::other)
    }
}

impl Drop for ServeHandle {
    fn drop(&mut self) {
        self.drain();
    }
}

/// Starts an HTTP/1 and HTTP/2 server on the plain TCP listener and takes ownership of the engine.
/// The host's router keeps its fallback and application routes.
/// A host can take [`Engine::faulted`] before passing its engine here.
///
/// # Errors
///
/// Returns an error if the listener cannot be made nonblocking or registered with the runtime.
///
/// # Panics
///
/// Outside a Tokio runtime with I/O and time enabled, or if the route prefixes or resulting Axum
/// route tree are invalid (for example, both the host and the door define `/health`).
pub fn serve(
    engine: Engine,
    listener: TcpListener,
    mut router: Router,
    mounts: Mounts<'_>,
    drain_timeout: Duration,
) -> io::Result<ServeHandle> {
    listener.set_nonblocking(true)?;
    let listener = AsyncListener::from_std(listener)?;
    let slot = Arc::new(Slot::starting());
    for (prefix, routes) in [
        (mounts.rpc, rpc_routes(slot.clone())),
        (mounts.probes, probe_routes(slot.clone())),
    ] {
        router = if prefix == "/" {
            router.merge(routes)
        } else {
            router.nest(prefix, routes)
        };
    }
    let engine = Arc::new(engine);
    slot.open(
        Arc::new(Logged::new(engine.clone())),
        EngineReadiness::new(engine.clone()),
    );
    let stop = CancellationToken::new();
    let task = tokio::spawn(run(
        engine,
        slot,
        listener,
        router,
        stop.clone(),
        drain_timeout,
    ));
    Ok(ServeHandle { stop, task })
}

/// Tracks Hyper's HTTP/2 stream tasks as well as the independently driven connections.
#[derive(Clone, Default)]
struct Streams {
    tasks: TaskTracker,
    expired: CancellationToken,
}

impl<F: Future + Send + 'static> Executor<F> for Streams {
    fn execute(&self, future: F) {
        let expired = self.expired.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                biased;
                () = expired.cancelled() => {}
                _ = future => {}
            }
        });
    }
}

async fn run(
    engine: Arc<Engine>,
    slot: Arc<Slot<Logged<Engine>, EngineReadiness>>,
    mut listener: AsyncListener,
    router: Router,
    stop: CancellationToken,
    drain_timeout: Duration,
) {
    let graceful = CancellationToken::new();
    let streams = Streams::default();
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            _ = connections.join_next(), if !connections.is_empty() => {}
            (stream, _) = Listener::accept(&mut listener) => {
                connections.spawn(connection(
                    stream, router.clone(), streams.clone(), graceful.clone(),
                ));
            }
        }
    }

    engine.begin_drain();
    slot.drain();
    drop(listener);
    graceful.cancel();
    // Closing the tracker allows wait to finish when it is empty. It can still register
    // streams until all connection tasks have ended.
    streams.tasks.close();
    if timeout(drain_timeout, async {
        while connections.join_next().await.is_some() {}
        streams.tasks.wait().await;
    })
    .await
    .is_err()
    {
        streams.expired.cancel();
        connections.shutdown().await;
        streams.tasks.wait().await;
    }
    slot.close();
    // Drain cleared the slot's references and the transport has joined every task that
    // could still have an admitted call or probe. The engine was never exposed to the router.
    Arc::into_inner(engine)
        .expect("only the server owns the drained engine")
        .close()
        .await;
}

async fn connection(
    stream: TcpStream,
    router: Router,
    streams: Streams,
    graceful: CancellationToken,
) {
    let mut builder = auto::Builder::new(streams);
    builder.http1().timer(TokioTimer::new());
    let mut connection =
        pin!(builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(router)));
    tokio::select! {
        _ = connection.as_mut() => {}
        () = graceful.cancelled() => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
    }
}
