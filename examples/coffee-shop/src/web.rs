//! Axum routes for the Coffee Shop Web UI and JSON API.
//!
//! These routes are mounted alongside the Ironflow X HTTP door by `ironflowx_host::serve`.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use ironflowx::proto::{
    Call, Client, EmitRequest, GetEventRequest, GetFunctionRequest, GetRunRequest,
    ListEventsRequest, ListRunsRequest, OpError, Operations, Run, RunError, RunStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::workflow::{
    FUNCTION_NAME, FaultState, ORDER_PLACED_EVENT, OrderPayload, STEP_NAMES, StepTrace,
    WorkerManager, WorkerSnapshot,
};

const INDEX_HTML: &str = include_str!("ui.html");

/// Shared state injected into the Axum routes.
#[derive(Clone)]
pub struct WebState {
    pub client: Arc<Client>,
    pub call: Arc<Call>,
    pub worker: Arc<WorkerManager>,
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

fn op_err_response(err: OpError) -> (StatusCode, Json<ApiError>) {
    let status = match err.kind {
        ironflowx::core::ErrorKind::Invalid => StatusCode::BAD_REQUEST,
        ironflowx::core::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        ironflowx::core::ErrorKind::Conflict => StatusCode::CONFLICT,
        ironflowx::core::ErrorKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(ApiError {
            error: err.to_string(),
        }),
    )
}

async fn get_state(State(state): State<WebState>) -> impl IntoResponse {
    match collect_state(&state).await {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err(err) => op_err_response(err).into_response(),
    }
}

async fn place_order(
    State(state): State<WebState>,
    Json(body): Json<PlaceOrderRequest>,
) -> impl IntoResponse {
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
    Json(body): Json<FaultState>,
) -> Json<FaultState> {
    Json(state.worker.set_faults(body).await)
}

async fn kill_worker(State(state): State<WebState>) -> Json<WorkerSnapshot> {
    Json(state.worker.kill().await)
}

async fn start_worker(State(state): State<WebState>) -> Json<WorkerSnapshot> {
    Json(state.worker.start().await)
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
        Err(err) if err.kind == ironflowx::core::ErrorKind::NotFound => None,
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

    let traces = state.worker.traces().await;

    let mut runs = Vec::with_capacity(run_page.runs.len());
    for summary in run_page.runs {
        let run_id_str = summary.run_id.to_string();
        let full = state
            .client
            .get_run(
                &state.call,
                GetRunRequest {
                    run_id: run_id_str.clone(),
                },
            )
            .await?;

        let order = resolve_order_payload(state, &full).await;
        let run_traces = traces.get(&run_id_str).cloned().unwrap_or_default();
        runs.push(to_run_view(full, order, run_traces));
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

async fn resolve_order_payload(state: &WebState, run: &Run) -> Option<OrderPayload> {
    if let Some(event_id) = run.event_id
        && let Ok(event) = state
            .client
            .get_event(&state.call, GetEventRequest::EventId(event_id.to_string()))
            .await
        && let Ok(order) = serde_json::from_slice::<OrderPayload>(&event.data)
    {
        return Some(order);
    }
    run.input
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<OrderPayload>(bytes).ok())
}

fn to_run_view(run: Run, order: Option<OrderPayload>, traces: Vec<StepTrace>) -> RunView {
    let status = match run.status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
    };
    RunView {
        run_id: run.run_id.to_string(),
        function: run.function,
        code: run.code,
        status: status.to_owned(),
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
