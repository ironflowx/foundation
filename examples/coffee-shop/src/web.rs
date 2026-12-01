//! Axum routes for the Coffee Shop Web UI and JSON API.
//!
//! These routes are mounted alongside the Ironflow X HTTP door by `ironflowx_host::serve`.

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use ironflowx::core::ErrorKind;
use ironflowx::proto::{
    Call, Client, EmitRequest, GetEventRequest, GetFunctionRequest, GetRunRequest,
    ListEventsRequest, ListRunsRequest, OpError, Operations, Run, RunError, RunStatus, RunSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::workflow::{
    FUNCTION_NAME, FaultState, ORDER_PLACED_EVENT, OrderPayload, STEP_NAMES, StepTrace,
    WorkerManager, WorkerSnapshot,
};

const INDEX_HTML: &str = include_str!("ui.html");
const TOKEN_HEADER: &str = "x-coffee-token";
const MAX_CACHED_RUNS: usize = 64;
const MAX_CACHED_ORDERS: usize = 128;

/// Bounded cache of immutable terminal runs and event order payloads to keep `/api/state` light.
#[derive(Default)]
pub struct StateCache {
    run_order: VecDeque<String>,
    terminal_runs: HashMap<String, Run>,
    event_order: VecDeque<String>,
    order_payloads: HashMap<String, OrderPayload>,
}

impl StateCache {
    fn get_terminal_run(&self, run_id: &str) -> Option<&Run> {
        self.terminal_runs.get(run_id)
    }

    fn insert_terminal_run(&mut self, run_id: String, run: Run) {
        if !self.terminal_runs.contains_key(&run_id) {
            if self.run_order.len() >= MAX_CACHED_RUNS
                && let Some(oldest) = self.run_order.pop_front()
            {
                self.terminal_runs.remove(&oldest);
            }
            self.run_order.push_back(run_id.clone());
        }
        self.terminal_runs.insert(run_id, run);
    }

    fn get_order_payload(&self, event_id: &str) -> Option<&OrderPayload> {
        self.order_payloads.get(event_id)
    }

    fn insert_order_payload(&mut self, event_id: String, payload: OrderPayload) {
        if !self.order_payloads.contains_key(&event_id) {
            if self.event_order.len() >= MAX_CACHED_ORDERS
                && let Some(oldest) = self.event_order.pop_front()
            {
                self.order_payloads.remove(&oldest);
            }
            self.event_order.push_back(event_id.clone());
        }
        self.order_payloads.insert(event_id, payload);
    }
}

/// Shared state injected into the Axum routes.
#[derive(Clone)]
pub struct WebState {
    pub client: Arc<Client>,
    pub call: Arc<Call>,
    pub worker: Arc<WorkerManager>,
    pub cache: Arc<Mutex<StateCache>>,
    pub api_token: Option<String>,
    pub data_dir: String,
    pub listen_addr: String,
}

/// Builds the application router merged with the Ironflow X HTTP door.
pub fn router(state: WebState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/state", get(get_state))
        .route("/api/orders", post(place_order))
        .route("/api/faults", post(update_faults))
        .route("/api/worker/kill", post(kill_worker))
        .route("/api/worker/start", post(start_worker))
        .with_state(state)
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShopState {
    pub now_ms: i64,
    pub data_dir: String,
    pub listen_addr: String,
    pub step_names: Vec<String>,
    pub function: Option<FunctionView>,
    pub worker: WorkerSnapshot,
    pub faults: FaultState,
    pub runs: Vec<RunView>,
    pub events: Vec<EventView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionView {
    pub name: String,
    pub code: String,
    pub triggers: Vec<String>,
    pub max_attempts: Option<u32>,
    pub first_delay_seconds: Option<u32>,
    pub max_delay_seconds: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunView {
    pub run_id: String,
    pub function: String,
    pub code: String,
    pub status: String,
    pub event_id: Option<String>,
    pub order: Option<OrderPayload>,
    pub created_at_ms: i64,
    pub due_at_ms: Option<i64>,
    pub lease_until_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    pub execution: u32,
    pub steps: u32,
    pub open_step: Option<String>,
    pub lost_leases: u32,
    pub body_failures: u32,
    pub output: Option<Value>,
    pub error: Option<ErrorView>,
    pub traces: Vec<StepTrace>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorView {
    pub code: Option<String>,
    pub message: String,
    pub step_position: Option<u32>,
    pub step_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventView {
    pub event_id: String,
    pub name: String,
    pub time_ms: i64,
    pub emitted_by: String,
    pub idempotency_key: Option<String>,
    pub data: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlaceOrderRequest {
    pub customer: String,
    pub drink: String,
    pub size: String,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaceOrderResponse {
    pub event_id: String,
    pub duplicate: bool,
}

#[derive(Debug, Serialize)]
struct ApiError {
    error: String,
}

fn check_api_token(
    state: &WebState,
    headers: &HeaderMap,
) -> Result<(), (StatusCode, Json<ApiError>)> {
    let Some(expected) = state.api_token.as_deref() else {
        return Ok(());
    };
    let provided = headers
        .get(TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ct_eq(provided.as_bytes(), expected.as_bytes()) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(ApiError {
                error: "missing or invalid session token".to_owned(),
            }),
        ))
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn op_err_response(err: OpError) -> (StatusCode, Json<ApiError>) {
    let status = match err.kind {
        ErrorKind::Invalid => StatusCode::BAD_REQUEST,
        ErrorKind::Unauthenticated => StatusCode::UNAUTHORIZED,
        ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        ErrorKind::NotFound => StatusCode::NOT_FOUND,
        ErrorKind::Conflict => StatusCode::CONFLICT,
        ErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(ApiError {
            error: err.to_string(),
        }),
    )
}

async fn get_state(State(state): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(resp) = check_api_token(&state, &headers) {
        return resp.into_response();
    }
    match collect_state(&state).await {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err(err) => op_err_response(err).into_response(),
    }
}

async fn place_order(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<PlaceOrderRequest>,
) -> impl IntoResponse {
    if let Err(resp) = check_api_token(&state, &headers) {
        return resp.into_response();
    }
    let customer = body.customer.trim();
    let drink = body.drink.trim();
    let size = body.size.trim();
    if customer.is_empty() || drink.is_empty() || size.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "customer, drink, and size must be non-empty".to_owned(),
            }),
        )
            .into_response();
    }

    let payload = OrderPayload {
        customer: customer.to_owned(),
        drink: drink.to_owned(),
        size: size.to_owned(),
    };
    let data = match serde_json::to_vec(&payload) {
        Ok(bytes) => bytes,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError {
                    error: format!("failed to serialize order: {err}"),
                }),
            )
                .into_response();
        }
    };
    let idempotency_key = body
        .idempotency_key
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty());

    let req = EmitRequest {
        name: ORDER_PLACED_EVENT.to_owned(),
        data: Some(data),
        idempotency_key,
        ..EmitRequest::default()
    };

    match state.client.emit(&state.call, req).await {
        Ok(emitted) => (
            StatusCode::CREATED,
            Json(PlaceOrderResponse {
                event_id: emitted.event_id.to_string(),
                duplicate: emitted.duplicate,
            }),
        )
            .into_response(),
        Err(err) => op_err_response(err).into_response(),
    }
}

async fn update_faults(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<FaultState>,
) -> impl IntoResponse {
    if let Err(resp) = check_api_token(&state, &headers) {
        return resp.into_response();
    }
    Json(state.worker.set_faults(body).await).into_response()
}

async fn kill_worker(State(state): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(resp) = check_api_token(&state, &headers) {
        return resp.into_response();
    }
    Json(state.worker.kill().await).into_response()
}

async fn start_worker(State(state): State<WebState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(resp) = check_api_token(&state, &headers) {
        return resp.into_response();
    }
    Json(state.worker.start().await).into_response()
}

/// Reads the live shop state by querying Ironflow X through `Client`.
pub async fn collect_state(state: &WebState) -> Result<ShopState, OpError> {
    let function = match state
        .client
        .get_function(
            &state.call,
            GetFunctionRequest {
                name: FUNCTION_NAME.to_owned(),
            },
        )
        .await
    {
        Ok(f) => Some(FunctionView {
            name: f.name,
            code: f.code,
            triggers: f.triggers,
            max_attempts: f.max_attempts,
            first_delay_seconds: f.first_delay_seconds,
            max_delay_seconds: f.max_delay_seconds,
        }),
        Err(err) if err.kind == ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };

    let run_page = state
        .client
        .list_runs(
            &state.call,
            ListRunsRequest {
                function: Some(FUNCTION_NAME.to_owned()),
                limit: NonZeroU32::new(24),
                ..ListRunsRequest::default()
            },
        )
        .await?;

    let traces = state.worker.traces().await;

    // Fetch any uncached run details before `list_events` so any terminal run observed here
    // is guaranteed to have its atomic `ironflowx.run.*` event visible in `event_page`.
    let mut hydrated = Vec::with_capacity(run_page.runs.len());
    for summary in run_page.runs {
        let run_id_str = summary.run_id.to_string();
        let run_traces = traces.get(&run_id_str).cloned().unwrap_or_default();
        let is_terminal = matches!(summary.status, RunStatus::Completed | RunStatus::Failed);

        let cached_run = if is_terminal {
            state
                .cache
                .lock()
                .await
                .get_terminal_run(&run_id_str)
                .cloned()
        } else {
            None
        };

        let full = if let Some(cached) = cached_run {
            Some(cached)
        } else {
            match state
                .client
                .get_run(
                    &state.call,
                    GetRunRequest {
                        run_id: run_id_str.clone(),
                    },
                )
                .await
            {
                Ok(run) => {
                    if matches!(run.status, RunStatus::Completed | RunStatus::Failed) {
                        state
                            .cache
                            .lock()
                            .await
                            .insert_terminal_run(run_id_str.clone(), run.clone());
                    }
                    Some(run)
                }
                Err(err) => {
                    tracing::warn!(
                        run_id = %run_id_str,
                        error = %err,
                        "get_run failed; using summary"
                    );
                    None
                }
            }
        };

        hydrated.push((summary, full, run_traces));
    }

    let event_page = state
        .client
        .list_events(
            &state.call,
            ListEventsRequest {
                limit: NonZeroU32::new(30),
                ..ListEventsRequest::default()
            },
        )
        .await?;

    // Seed the immutable order payload cache from the events page we just fetched.
    {
        let mut cache = state.cache.lock().await;
        for ev in &event_page.events {
            if ev.name == ORDER_PLACED_EVENT
                && let Ok(order) = serde_json::from_slice::<OrderPayload>(&ev.data)
            {
                cache.insert_order_payload(ev.event_id.to_string(), order);
            }
        }
    }

    let mut runs = Vec::with_capacity(hydrated.len());
    for (summary, full, run_traces) in hydrated {
        let order = resolve_order_payload(
            state,
            summary.event_id.map(|id| id.to_string()),
            full.as_ref().and_then(|r| r.input.as_deref()),
        )
        .await;

        let view = match full {
            Some(run) => to_run_view(run, order, run_traces),
            None => to_summary_run_view(summary, order, run_traces),
        };
        runs.push(view);
    }

    let events = event_page
        .events
        .into_iter()
        .map(|ev| EventView {
            event_id: ev.event_id.to_string(),
            name: ev.name,
            time_ms: ev.time.as_millis(),
            emitted_by: ev.emitted_by.to_string(),
            idempotency_key: ev.idempotency_key,
            data: serde_json::from_slice(&ev.data).unwrap_or(Value::Null),
        })
        .collect();

    Ok(ShopState {
        now_ms: now_millis(),
        data_dir: state.data_dir.clone(),
        listen_addr: state.listen_addr.clone(),
        step_names: STEP_NAMES.iter().map(|s| (*s).to_owned()).collect(),
        function,
        worker: state.worker.status().await,
        faults: state.worker.faults().await,
        runs,
        events,
    })
}

async fn resolve_order_payload(
    state: &WebState,
    event_id: Option<String>,
    run_input: Option<&[u8]>,
) -> Option<OrderPayload> {
    if let Some(event_id) = event_id {
        if let Some(cached) = state
            .cache
            .lock()
            .await
            .get_order_payload(&event_id)
            .cloned()
        {
            return Some(cached);
        }
        if let Ok(event) = state
            .client
            .get_event(&state.call, GetEventRequest::EventId(event_id.clone()))
            .await
            && let Ok(order) = serde_json::from_slice::<OrderPayload>(&event.data)
        {
            state
                .cache
                .lock()
                .await
                .insert_order_payload(event_id, order.clone());
            return Some(order);
        }
    }
    run_input.and_then(|bytes| serde_json::from_slice::<OrderPayload>(bytes).ok())
}

fn status_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
    }
}

fn to_run_view(run: Run, order: Option<OrderPayload>, traces: Vec<StepTrace>) -> RunView {
    RunView {
        run_id: run.run_id.to_string(),
        function: run.function,
        code: run.code,
        status: status_str(run.status).to_owned(),
        event_id: run.event_id.map(|id| id.to_string()),
        order,
        created_at_ms: run.created_at.as_millis(),
        due_at_ms: run.due_at.map(|t| t.as_millis()),
        lease_until_ms: run.lease_until.map(|t| t.as_millis()),
        ended_at_ms: run.ended_at.map(|t| t.as_millis()),
        execution: run.execution,
        steps: run.steps,
        open_step: run.step,
        lost_leases: run.lost_leases,
        body_failures: run.body_failures,
        output: run
            .output
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok()),
        error: run.error.map(to_error_view),
        traces,
    }
}

fn to_summary_run_view(
    summary: RunSummary,
    order: Option<OrderPayload>,
    traces: Vec<StepTrace>,
) -> RunView {
    RunView {
        run_id: summary.run_id.to_string(),
        function: summary.function,
        code: summary.code,
        status: status_str(summary.status).to_owned(),
        event_id: summary.event_id.map(|id| id.to_string()),
        order,
        created_at_ms: summary.created_at.as_millis(),
        due_at_ms: summary.due_at.map(|t| t.as_millis()),
        lease_until_ms: summary.lease_until.map(|t| t.as_millis()),
        ended_at_ms: summary.ended_at.map(|t| t.as_millis()),
        execution: summary.execution,
        steps: summary.steps,
        open_step: summary.step,
        lost_leases: summary.lost_leases,
        body_failures: summary.body_failures,
        output: None,
        error: summary.error.map(|e| ErrorView {
            code: e.code,
            message: String::new(),
            step_position: e.step.as_ref().map(|s| s.position),
            step_name: e.step.map(|s| s.name),
        }),
        traces,
    }
}

fn to_error_view(err: RunError) -> ErrorView {
    ErrorView {
        code: err.code,
        message: err.message,
        step_position: err.step.as_ref().map(|s| s.position),
        step_name: err.step.map(|s| s.name),
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_err_maps_auth_kinds_to_401_and_403() {
        let unauth = op_err_response(OpError {
            kind: ErrorKind::Unauthenticated,
            message: "bad key".to_owned(),
            hint: None,
            reason: None,
        });
        assert_eq!(unauth.0, StatusCode::UNAUTHORIZED);

        let denied = op_err_response(OpError {
            kind: ErrorKind::PermissionDenied,
            message: "missing scope".to_owned(),
            hint: None,
            reason: None,
        });
        assert_eq!(denied.0, StatusCode::FORBIDDEN);
    }

    #[test]
    fn ct_eq_compares_bytes_accurately() {
        assert!(ct_eq(b"secret-token", b"secret-token"));
        assert!(!ct_eq(b"secret-token", b"secret-tokeN"));
        assert!(!ct_eq(b"secret", b"secret-token"));
    }
}
