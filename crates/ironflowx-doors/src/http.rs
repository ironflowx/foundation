//! The HTTP door: Connect, gRPC and gRPC-Web on the same handlers, with `/health` and `/ready`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use axum::Router;
use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response as HttpResponse;
use axum::routing::{any_service, get};
use connectrpc::{
    Chain, CompressionRegistry, ConnectError, ConnectRpcService, Encodable, Limits, RequestContext,
    Response, ServiceRequest, ServiceResult,
};
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{HeaderMap, HeaderName, StatusCode};
use ironflowx_core::{ErrorKind, Secret};
use ironflowx_proto::wire::{
    self, EnvironmentServiceServer, EventServiceServer, ExecutionServiceServer,
    FunctionServiceServer, IdentityServiceServer, KeyServiceServer, RunServiceServer,
};
use ironflowx_proto::{Call, OpError, Operation, Operations, for_each_operation};

use crate::{Readiness, Slot, State, WaitingOn};

/// The HTTP door of the engine in `slot`: its RPCs, `/health` and `/ready`.
pub fn router<O: Operations + 'static, R: Readiness + 'static>(slot: Arc<Slot<O, R>>) -> Router {
    // Axum takes the second router's default fallback when both routers have one.
    // Layer the empty router so only unmatched requests reach this logger.
    let unmatched = Router::new().layer(middleware::from_fn(log_unknown_rpc));
    rpc_routes(slot.clone())
        .merge(probe_routes(slot))
        .merge(unmatched)
}

/// The HTTP door's RPCs at their operation paths. The host controls the fallback.
pub fn rpc_routes<O: Operations + 'static, R: Readiness + 'static>(
    slot: Arc<Slot<O, R>>,
) -> Router {
    let limits = Limits::default()
        .with_max_request_body_size(wire::MAX_MESSAGE)
        .with_max_message_size(wire::MAX_MESSAGE);
    let events = EventServiceServer::new(Door(slot.clone()));
    let identity = IdentityServiceServer::new(Door(slot.clone()));
    let environments = EnvironmentServiceServer::new(Door(slot.clone()));
    let keys = KeyServiceServer::new(Door(slot.clone()));
    let functions = FunctionServiceServer::new(Door(slot.clone()));
    let runs = RunServiceServer::new(Door(slot.clone()));
    let executions = ExecutionServiceServer::new(Door(slot));
    let services = Chain(
        events,
        Chain(
            identity,
            Chain(
                environments,
                Chain(keys, Chain(functions, Chain(runs, executions))),
            ),
        ),
    );
    let rpcs = ConnectRpcService::new(services)
        .with_limits(limits)
        // Another crate of the build may switch gzip or zstd on in `connectrpc`.
        .with_compression(CompressionRegistry::new());
    let mut routes = Router::new();
    for op in Operation::ALL {
        let operation = op.rpc();
        // ConnectRPC decides which HTTP methods each RPC and protocol accept.
        let service = any_service(rpcs.clone()).layer(middleware::from_fn(move |req, next| {
            log_refusal(operation, req, next)
        }));
        routes = routes.route(&format!("/{operation}"), service);
    }
    routes
}

/// The HTTP door's probes at `/health` and `/ready`.
pub fn probe_routes<O: Operations + 'static, R: Readiness + 'static>(
    slot: Arc<Slot<O, R>>,
) -> Router {
    Router::new()
        .route("/health", get(|| async { StatusCode::OK }))
        .route("/ready", get(move || async move { ready(&slot).await }))
}

/// Shared with the generated handler through the request extensions. An operation owns its
/// own log once it is admitted. A wire refusal that doesn't reach the handler has no domain kind.
#[derive(Clone, Default)]
struct Dispatch(Arc<OnceLock<DispatchOutcome>>);

enum DispatchOutcome {
    Admitted,
    Refused(ErrorKind),
}

/// Logs once unless admission handed the record to the Operations adapter.
struct RefusalLog {
    dispatch: Dispatch,
    operation: &'static str,
    started: Instant,
    finished: bool,
}

impl Drop for RefusalLog {
    fn drop(&mut self) {
        let outcome = match self.dispatch.0.get() {
            Some(DispatchOutcome::Admitted) => return,
            Some(DispatchOutcome::Refused(kind)) => kind.as_str(),
            None if self.finished => "refused",
            None => "cancelled",
        };
        tracing::info!(
            operation = self.operation,
            outcome,
            duration_ms = self.started.elapsed().as_secs_f64() * 1000.0,
            "call"
        );
    }
}

async fn log_refusal(operation: &'static str, mut req: Request, next: Next) -> HttpResponse {
    let dispatch = Dispatch::default();
    req.extensions_mut().insert(dispatch.clone());
    let mut log = RefusalLog {
        dispatch,
        operation,
        started: Instant::now(),
        finished: false,
    };
    let response = next.run(req).await;
    log.finished = true;
    response
}

async fn log_unknown_rpc(req: Request, next: Next) -> HttpResponse {
    if req.uri().path().starts_with("/ironflowx.v1.") {
        log_refusal("unknown", req, next).await
    } else {
        next.run(req).await
    }
}

type Json = (StatusCode, [(HeaderName, &'static str); 1], &'static str);

async fn ready<O: Operations, R: Readiness>(slot: &Slot<O, R>) -> Json {
    let (status, body) = match slot.ready().await {
        Ok(()) => (StatusCode::OK, r#"{"ready":true}"#),
        Err(waiting_on) => (
            StatusCode::SERVICE_UNAVAILABLE,
            match waiting_on {
                WaitingOn::Open => r#"{"ready":false,"waiting_on":"open"}"#,
                WaitingOn::ControlPlane => r#"{"ready":false,"waiting_on":"control_plane"}"#,
                WaitingOn::Ledger => r#"{"ready":false,"waiting_on":"ledger"}"#,
            },
        ),
    };
    (status, [(CONTENT_TYPE, "application/json")], body)
}

impl<O: Operations, R: Readiness> Slot<O, R> {
    fn operations(&self) -> Result<Arc<O>, OpError> {
        let state = self.0.lock().expect("slot lock");
        let (hint, reason) = match &*state {
            State::Open(operations, _) => return Ok(operations.clone()),
            State::Starting => ("the engine is starting", None),
            State::Draining | State::Closed => (
                "the engine is stopping",
                Some(OpError::ENGINE_STOPPING.into()),
            ),
        };
        Err(OpError {
            reason,
            kind: ErrorKind::Unavailable,
            message: "the engine is unavailable".into(),
            hint: Some(hint.into()),
        })
    }

    async fn ready(&self) -> Result<(), WaitingOn> {
        let readiness = match &*self.0.lock().expect("slot lock") {
            State::Open(_, readiness) => readiness.clone(),
            _ => return Err(WaitingOn::Open),
        };
        let health = readiness.ready().await;
        // The health read may have waited while the host stopped admitting calls.
        if matches!(*self.0.lock().expect("slot lock"), State::Open(..)) {
            health
        } else {
            Err(WaitingOn::Open)
        }
    }
}

fn refused(e: OpError) -> ConnectError {
    wire::connect_error(&e)
}

struct Door<O: Operations, R: Readiness>(Arc<Slot<O, R>>);

impl<O: Operations, R: Readiness> Door<O, R> {
    /// Finishes validation before letting the operation take over the call.
    fn admit<T, U>(&self, ctx: &RequestContext, request: T) -> Result<(Arc<O>, U), ConnectError>
    where
        T: TryInto<U, Error = OpError>,
    {
        let checked = request
            .try_into()
            .and_then(|request| self.0.operations().map(|operations| (operations, request)));
        if let Some(dispatch) = ctx.extensions().get::<Dispatch>() {
            let outcome = match &checked {
                Ok(_) => DispatchOutcome::Admitted,
                Err(e) => DispatchOutcome::Refused(e.kind),
            };
            let _ = dispatch.0.set(outcome);
        }
        checked.map_err(refused)
    }
}

/// A handler admits the request, calls the operation once and returns its answer.
macro_rules! handlers {
    ($(
        $service:ident {
            $($method:ident $operation:ident: $request:ty | wire::$wire_request:ident
                => $response:ty | $wire_response:ident,
                scope $scope:ident, $effect:ident;)*
        }
    )*) => {
        $(
            impl<O: Operations + 'static, R: Readiness + 'static> wire::$service for Door<O, R> {
                $(
                    async fn $method<'a>(
                        &'a self,
                        ctx: RequestContext,
                        request: ServiceRequest<'_, wire::$wire_request>,
                    ) -> ServiceResult<impl Encodable<wire::$wire_response> + Send + use<'a, O, R>> {
                        let (operations, request) = self.admit(&ctx, request.to_owned_message())?;
                        let answer = operations.$method(&call(ctx.headers()), request).await;
                        Response::ok(wire::$wire_response::from(answer.map_err(refused)?))
                    }
                )*
            }
        )*
    };
}

for_each_operation!(handlers);

/// The call a request makes: with the key of its one `Authorization` header, or with none. No
/// value but a Bearer key is passed on (architecture.md, Wire).
fn call(headers: &HeaderMap) -> Call {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return Call::anonymous();
    };
    let (None, Ok(text)) = (values.next(), value.to_str()) else {
        return malformed();
    };
    let (scheme, key) = text.split_once(' ').unwrap_or((text, ""));
    match key.trim_start_matches(' ') {
        _ if !scheme.eq_ignore_ascii_case("bearer") => malformed(),
        "" => Call::anonymous(),
        key => Call::with_key(Secret::new(key.to_owned())),
    }
}

/// A credential that is no Bearer key is a malformed key, which `Operations` answers as such.
fn malformed() -> Call {
    Call::with_key(Secret::new(wire::MALFORMED_KEY.to_owned()))
}
