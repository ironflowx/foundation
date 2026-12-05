//! The `fulfill-order` workflow and in-process barista worker.
//!
//! Every engine call goes through [`ironflowx::proto::Client`] over the embedded HTTP door.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ironflowx::core::{ErrorKind, limits};
use ironflowx::proto::{
    BeginStepRequest, BeginStepResponse, Call, Claim, ClaimRunRequest, Client, CompleteRunRequest,
    CompleteStepRequest, CompleteStepResponse, FailRunRequest, FailStepRequest, FailStepResponse,
    OpError, Operations, PutFunctionRequest, RunError,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Name of the workflow function registered in the engine.
pub const FUNCTION_NAME: &str = "fulfill-order";
/// Code version label carried on claims so workers only claim code they know how to run.
pub const FUNCTION_CODE: &str = "v1";
/// Event name that triggers a new order fulfillment run.
pub const ORDER_PLACED_EVENT: &str = "order.placed";
/// Minimum lease length allowed by execution rules, keeping crash recovery snappy in the UI.
pub const LEASE_SECONDS: u32 = 10;
/// Long-poll window for `claim_run` so the worker stays reactive without busy-looping.
pub const CLAIM_WAIT_SECONDS: u32 = 2;

/// Ordered step names executed by [`FUNCTION_NAME`].
pub const STEP_NAMES: [&str; 4] = [
    "validate_order",
    "charge_payment",
    "brew_drink",
    "serve_order",
];

/// Retry policy registered on [`FUNCTION_NAME`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub first_delay_seconds: u32,
    pub max_delay_seconds: u32,
}

impl RetryPolicy {
    /// Default interactive demo policy: 3 attempts with 2s..10s backoff.
    pub const fn demo() -> Self {
        Self {
            max_attempts: 3,
            first_delay_seconds: 2,
            max_delay_seconds: 10,
        }
    }

    /// Snappy retry policy for automated tests.
    pub const fn fast() -> Self {
        Self {
            max_attempts: 3,
            first_delay_seconds: 1,
            max_delay_seconds: 4,
        }
    }
}

/// Simulated work duration for each step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepDelays {
    pub validate: Duration,
    pub charge: Duration,
    pub brew: Duration,
    pub serve: Duration,
}

impl StepDelays {
    /// Paced for watching steps move across the board and clicking Kill Worker mid-flight.
    pub const fn demo() -> Self {
        Self {
            validate: Duration::from_millis(550),
            charge: Duration::from_millis(1100),
            brew: Duration::from_millis(2400),
            serve: Duration::from_millis(450),
        }
    }

    /// Short delays for automated integration tests.
    pub const fn fast() -> Self {
        Self {
            validate: Duration::from_millis(15),
            charge: Duration::from_millis(15),
            brew: Duration::from_millis(25),
            serve: Duration::from_millis(15),
        }
    }
}

/// Returns the `PutFunctionRequest` that defines [`FUNCTION_NAME`].
pub fn function_definition(policy: RetryPolicy) -> PutFunctionRequest {
    PutFunctionRequest {
        name: FUNCTION_NAME.to_owned(),
        code: FUNCTION_CODE.to_owned(),
        triggers: vec![ORDER_PLACED_EVENT.to_owned()],
        max_attempts: Some(policy.max_attempts),
        first_delay_seconds: Some(policy.first_delay_seconds),
        max_delay_seconds: Some(policy.max_delay_seconds),
        run_timeout_seconds: None,
        step_timeout_seconds: None,
    }
}

/// Maximum UTF-8 byte length for each order field (`customer`, `drink`, `size`).
/// Keeps serialized order inputs well below `limits::MAX_STEP_INPUT_BYTES`.
pub const MAX_ORDER_FIELD_BYTES: usize = 256;
/// Maximum UTF-8 byte length for worker-generated error messages sent to `fail_run`.
const MAX_ERROR_MESSAGE_BYTES: usize = 256;

/// Validates and trims an order payload at both HTTP admission and worker claim handling.
pub fn validate_order_payload(order: OrderPayload) -> Result<OrderPayload, String> {
    let customer = order.customer.trim();
    let drink = order.drink.trim();
    let size = order.size.trim();
    if customer.is_empty() || drink.is_empty() || size.is_empty() {
        return Err("customer, drink, and size must be non-empty".to_owned());
    }
    if customer.len() > MAX_ORDER_FIELD_BYTES
        || drink.len() > MAX_ORDER_FIELD_BYTES
        || size.len() > MAX_ORDER_FIELD_BYTES
    {
        return Err(format!(
            "customer, drink, and size must each be at most {MAX_ORDER_FIELD_BYTES} bytes"
        ));
    }
    Ok(OrderPayload {
        customer: customer.to_owned(),
        drink: drink.to_owned(),
        size: size.to_owned(),
    })
}

/// JSON payload carried in each `order.placed` event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrderPayload {
    pub customer: String,
    pub drink: String,
    pub size: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ValidatedOrder {
    customer: String,
    drink: String,
    size: String,
    price_cents: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PaymentReceipt {
    receipt_id: String,
    charged_cents: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BrewedDrink {
    drink: String,
    size: String,
    attempt: u32,
    notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServedReceipt {
    customer: String,
    drink: String,
    size: String,
    total_cents: u32,
    receipt_id: String,
    served_by_worker: u32,
}

/// Controls how `brew_drink` behaves when executed.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EspressoMode {
    #[default]
    Healthy,
    /// Fails attempt 1 with a retryable error, then succeeds on attempt 2+.
    Flaky,
    /// Fails every attempt until `max_attempts` is exhausted.
    Broken,
}

/// Live fault injection settings toggled from the Web UI or tests.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FaultState {
    pub espresso_mode: EspressoMode,
    /// One-shot trigger: crashes the worker right after opening `charge_payment` (`once: true`).
    pub crash_on_charge_once: bool,
}

/// Partial update for [`FaultState`] so changing one toggle never overwrites another.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FaultPatch {
    pub espresso_mode: Option<EspressoMode>,
    pub crash_on_charge_once: Option<bool>,
}

/// Kind of observation recorded by the in-process worker for a run's step timeline.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepTraceKind {
    Started,
    Executed,
    Replayed,
    Retrying,
    Failed,
    Crashed,
}

/// One in-memory step observation for the live UI timeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StepTrace {
    pub position: u32,
    pub name: String,
    pub once: bool,
    pub execution: u32,
    pub attempt: Option<u32>,
    pub kind: StepTraceKind,
    pub detail: String,
    pub at_ms: i64,
}

/// Snapshot of the worker's current status returned to the Web UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkerSnapshot {
    pub running: bool,
    pub worker_id: u32,
    pub current_run_id: Option<String>,
    pub current_step: Option<String>,
    pub last_notice: Option<String>,
}

struct ActiveWorker {
    id: u32,
    stop: CancellationToken,
    handle: JoinHandle<()>,
}

#[derive(Default)]
struct LiveActivity {
    active_worker_id: Option<u32>,
    current_run_id: Option<String>,
    current_step: Option<String>,
    last_notice: Option<String>,
}

#[derive(Default)]
struct WorkerLifecycle {
    active: Option<ActiveWorker>,
    next_worker_id: u32,
    shutting_down: bool,
}

const MAX_TRACED_RUNS: usize = 64;
const MAX_TRACES_PER_RUN: usize = 64;

#[derive(Default)]
struct TraceStore {
    order: VecDeque<String>,
    entries: HashMap<String, Vec<StepTrace>>,
}

impl TraceStore {
    fn push(&mut self, run_id: &str, trace: StepTrace) {
        if !self.entries.contains_key(run_id) {
            if self.order.len() >= MAX_TRACED_RUNS
                && let Some(oldest) = self.order.pop_front()
            {
                self.entries.remove(&oldest);
            }
            self.order.push_back(run_id.to_owned());
        }
        let list = self.entries.entry(run_id.to_owned()).or_default();
        list.push(trace);
        if list.len() > MAX_TRACES_PER_RUN {
            let drain_count = list.len() - MAX_TRACES_PER_RUN;
            list.drain(0..drain_count);
        }
    }

    fn snapshot(&self) -> HashMap<String, Vec<StepTrace>> {
        self.entries.clone()
    }
}

/// Shared worker controller, fault toggles, and live per-run trace buffer.
pub struct WorkerManager {
    client: Arc<Client>,
    call: Arc<Call>,
    delays: StepDelays,
    faults: Arc<Mutex<FaultState>>,
    traces: Arc<Mutex<TraceStore>>,
    live: Arc<Mutex<LiveActivity>>,
    lifecycle: Arc<Mutex<WorkerLifecycle>>,
}

impl WorkerManager {
    /// Creates a new manager in the stopped state; call [`Self::start`] to begin claiming runs.
    pub fn new(client: Arc<Client>, call: Arc<Call>, delays: StepDelays) -> Self {
        Self {
            client,
            call,
            delays,
            faults: Arc::new(Mutex::new(FaultState::default())),
            traces: Arc::new(Mutex::new(TraceStore::default())),
            live: Arc::new(Mutex::new(LiveActivity::default())),
            lifecycle: Arc::new(Mutex::new(WorkerLifecycle::default())),
        }
    }

    /// Reads the current fault toggles.
    pub async fn faults(&self) -> FaultState {
        *self.faults.lock().await
    }

    /// Replaces the full fault state (convenience helper for tests).
    pub async fn set_faults(&self, state: FaultState) -> FaultState {
        let mut guard = self.faults.lock().await;
        *guard = state;
        *guard
    }

    /// Applies a partial fault update so changing one control never overwrites another.
    pub async fn patch_faults(&self, patch: FaultPatch) -> FaultState {
        let mut guard = self.faults.lock().await;
        if let Some(mode) = patch.espresso_mode {
            guard.espresso_mode = mode;
        }
        if let Some(crash) = patch.crash_on_charge_once {
            guard.crash_on_charge_once = crash;
        }
        *guard
    }

    /// Returns a cloned snapshot of all in-memory step traces keyed by run ID.
    pub async fn traces(&self) -> HashMap<String, Vec<StepTrace>> {
        self.traces.lock().await.snapshot()
    }

    /// Returns the worker's live status.
    pub async fn status(&self) -> WorkerSnapshot {
        let mut lc = self.lifecycle.lock().await;
        if lc.active.as_ref().is_some_and(|w| w.handle.is_finished()) {
            lc.active = None;
        }
        let running = lc.active.is_some();
        let worker_id = match lc.active.as_ref() {
            Some(w) => w.id,
            None => lc.next_worker_id,
        };
        drop(lc);

        let live = self.live.lock().await;
        WorkerSnapshot {
            running,
            worker_id,
            current_run_id: if running {
                live.current_run_id.clone()
            } else {
                None
            },
            current_step: if running {
                live.current_step.clone()
            } else {
                None
            },
            last_notice: live.last_notice.clone(),
        }
    }

    /// Starts the in-process barista worker if not running and not shutting down.
    pub async fn start(&self) -> WorkerSnapshot {
        let mut lc = self.lifecycle.lock().await;
        if lc.shutting_down {
            drop(lc);
            return self.status().await;
        }
        if lc.active.as_ref().is_some_and(|w| !w.handle.is_finished()) {
            drop(lc);
            return self.status().await;
        }

        lc.next_worker_id += 1;
        let worker_id = lc.next_worker_id;

        {
            let mut live = self.live.lock().await;
            live.active_worker_id = Some(worker_id);
            live.current_run_id = None;
            live.current_step = None;
            live.last_notice = Some(format!("Barista worker #{worker_id} is online."));
        }

        let stop = CancellationToken::new();
        let ctx = WorkerCtx {
            worker_id,
            client: self.client.clone(),
            call: self.call.clone(),
            delays: self.delays,
            faults: self.faults.clone(),
            traces: self.traces.clone(),
            live: self.live.clone(),
            stop: stop.clone(),
        };
        let handle = tokio::spawn(run_worker_loop(ctx));
        lc.active = Some(ActiveWorker {
            id: worker_id,
            stop,
            handle,
        });
        drop(lc);
        self.status().await
    }

    /// Aborts the worker immediately without releasing any held lease, simulating a hard crash.
    /// Holds the lifecycle lock across the join so concurrent starts serialize cleanly.
    pub async fn kill(&self) -> WorkerSnapshot {
        let mut lc = self.lifecycle.lock().await;
        if let Some(worker) = lc.active.take() {
            worker.handle.abort();
            let _ = worker.handle.await;
            let mut live = self.live.lock().await;
            let notice = match (&live.current_run_id, &live.current_step) {
                (Some(run_id), Some(step)) => format!(
                    "Killed worker #{} mid-step `{step}` on run {} without releasing its lease. \
                     Restart the worker to watch lease expiry and replay.",
                    worker.id,
                    short_id(run_id)
                ),
                _ => format!(
                    "Killed worker #{}. Orders will queue until you restart it.",
                    worker.id
                ),
            };
            live.active_worker_id = None;
            live.current_run_id = None;
            live.current_step = None;
            live.last_notice = Some(notice);
        }
        drop(lc);
        self.status().await
    }

    /// Stops the worker cleanly during server shutdown and rejects any subsequent starts.
    pub async fn graceful_stop(&self) {
        let mut lc = self.lifecycle.lock().await;
        lc.shutting_down = true;
        if let Some(worker) = lc.active.take() {
            worker.stop.cancel();
            let _ = worker.handle.await;
            let mut live = self.live.lock().await;
            live.active_worker_id = None;
            live.current_run_id = None;
            live.current_step = None;
        }
    }
}

struct WorkerCtx {
    worker_id: u32,
    client: Arc<Client>,
    call: Arc<Call>,
    delays: StepDelays,
    faults: Arc<Mutex<FaultState>>,
    traces: Arc<Mutex<TraceStore>>,
    live: Arc<Mutex<LiveActivity>>,
    stop: CancellationToken,
}

impl WorkerCtx {
    async fn set_active(&self, run_id: Option<String>, step: Option<String>) {
        let mut live = self.live.lock().await;
        if live.active_worker_id == Some(self.worker_id) {
            live.current_run_id = run_id;
            live.current_step = step;
        }
    }

    async fn set_notice(&self, notice: String) {
        let mut live = self.live.lock().await;
        live.last_notice = Some(notice);
    }

    async fn push_trace(&self, run_id: &str, trace: StepTrace) {
        self.traces.lock().await.push(run_id, trace);
    }
}

enum ClaimOutcome {
    Done,
    SimulatedCrash,
}

async fn run_worker_loop(ctx: WorkerCtx) {
    let target = format!("{FUNCTION_NAME}@{FUNCTION_CODE}");
    loop {
        if ctx.stop.is_cancelled() {
            break;
        }
        let claim_req = ClaimRunRequest {
            functions: vec![target.clone()],
            lease_seconds: Some(LEASE_SECONDS),
            wait_seconds: Some(CLAIM_WAIT_SECONDS),
        };
        let claimed = tokio::select! {
            biased;
            () = ctx.stop.cancelled() => break,
            res = ctx.client.claim_run(&ctx.call, claim_req) => res,
        };

        match claimed {
            Ok(Some(claim)) => {
                let run_id = claim.lease.run.to_string();
                let outcome = execute_claim(&ctx, claim).await;
                ctx.set_active(None, None).await;
                if matches!(outcome, ClaimOutcome::SimulatedCrash) {
                    break;
                }
                tracing::debug!(worker = ctx.worker_id, run_id, "finished claim handling");
            }
            Ok(None) => {}
            Err(err) if err.kind == ErrorKind::Unavailable => {
                if ctx.stop.is_cancelled() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(err) => {
                tracing::warn!(worker = ctx.worker_id, error = %err, "claim_run failed");
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        }
    }
}

async fn execute_claim(ctx: &WorkerCtx, claim: Claim) -> ClaimOutcome {
    let run_id = claim.lease.run.to_string();
    let execution = claim.lease.execution;
    let lease = claim.lease.to_string();

    let order = match parse_order(&claim) {
        Ok(order) => order,
        Err(reason) => {
            if let Err(err) = ctx
                .client
                .fail_run(
                    &ctx.call,
                    FailRunRequest {
                        lease,
                        code: Some("coffee.invalid_order".to_owned()),
                        message: Some(reason),
                        final_failure: Some(true),
                        ..FailRunRequest::default()
                    },
                )
                .await
            {
                log_op_error(ctx.worker_id, "fail_run(invalid_order)", &err);
            }
            return ClaimOutcome::Done;
        }
    };

    // Step 1: validate_order (idempotent)
    let validated: ValidatedOrder =
        match run_validate_step(ctx, &run_id, execution, &lease, &order).await {
            StepFlow::Value(v) => v,
            StepFlow::Stop => return ClaimOutcome::Done,
            StepFlow::Crash => return ClaimOutcome::SimulatedCrash,
        };

    // Step 2: charge_payment (`once: true` — non-idempotent side effect)
    let receipt: PaymentReceipt =
        match run_charge_step(ctx, &run_id, execution, &lease, &validated).await {
            StepFlow::Value(v) => v,
            StepFlow::Stop => return ClaimOutcome::Done,
            StepFlow::Crash => return ClaimOutcome::SimulatedCrash,
        };

    // Step 3: brew_drink (may fail under Flaky or Broken espresso modes)
    let brewed: BrewedDrink = match run_brew_step(ctx, &run_id, execution, &lease, &validated).await
    {
        StepFlow::Value(v) => v,
        StepFlow::Stop => return ClaimOutcome::Done,
        StepFlow::Crash => return ClaimOutcome::SimulatedCrash,
    };

    // Step 4: serve_order (marks drink ready)
    let served: ServedReceipt = match run_serve_step(
        ctx, &run_id, execution, &lease, &validated, &receipt, &brewed,
    )
    .await
    {
        StepFlow::Value(v) => v,
        StepFlow::Stop => return ClaimOutcome::Done,
        StepFlow::Crash => return ClaimOutcome::SimulatedCrash,
    };

    if ctx.stop.is_cancelled() {
        return ClaimOutcome::Done;
    }

    // Complete the run; the engine atomically appends `ironflowx.run.completed`.
    let output = serde_json::to_vec(&served).ok();
    if let Err(err) = ctx
        .client
        .complete_run(
            &ctx.call,
            CompleteRunRequest {
                lease,
                steps: 4,
                output,
            },
        )
        .await
    {
        log_op_error(ctx.worker_id, "complete_run", &err);
    }
    ClaimOutcome::Done
}

enum StepFlow<T> {
    Value(T),
    Stop,
    Crash,
}

async fn run_validate_step(
    ctx: &WorkerCtx,
    run_id: &str,
    execution: u32,
    lease: &str,
    order: &OrderPayload,
) -> StepFlow<ValidatedOrder> {
    let pos = 1;
    let name = STEP_NAMES[0];
    ctx.set_active(Some(run_id.to_owned()), Some(name.to_owned()))
        .await;

    let input = serde_json::to_vec(order).ok();
    match begin(ctx, lease, pos, name, false, input).await {
        Ok(BeginStepResponse::Run { attempt, .. }) => {
            ctx.push_trace(
                run_id,
                trace(
                    pos,
                    name,
                    false,
                    execution,
                    Some(attempt),
                    StepTraceKind::Started,
                    "Checking drink and pricing",
                ),
            )
            .await;
            if !sleep_or_cancel(ctx.delays.validate, &ctx.stop).await {
                return StepFlow::Stop;
            }

            let validated = ValidatedOrder {
                customer: order.customer.clone(),
                drink: order.drink.clone(),
                size: order.size.clone(),
                price_cents: drink_price_cents(&order.drink, &order.size),
            };
            complete_typed(
                ctx,
                run_id,
                execution,
                attempt,
                lease,
                pos,
                name,
                false,
                &validated,
                format!(
                    "Validated {} ({}, {})",
                    validated.drink,
                    validated.size,
                    format_cents(validated.price_cents)
                ),
            )
            .await
        }
        Ok(BeginStepResponse::Completed { output }) => {
            replayed_typed(ctx, run_id, execution, pos, name, false, &output).await
        }
        Ok(BeginStepResponse::Failed { error }) => {
            fail_run_from_step(ctx, run_id, execution, lease, pos, name, false, &error).await;
            StepFlow::Stop
        }
        // No step here sleeps, and a sleep would end the execution too.
        Ok(BeginStepResponse::Ended(_) | BeginStepResponse::Sleeping { .. }) => StepFlow::Stop,
        Err(err) => {
            log_op_error(ctx.worker_id, "begin_step(validate_order)", &err);
            StepFlow::Stop
        }
    }
}

async fn run_charge_step(
    ctx: &WorkerCtx,
    run_id: &str,
    execution: u32,
    lease: &str,
    order: &ValidatedOrder,
) -> StepFlow<PaymentReceipt> {
    let pos = 2;
    let name = STEP_NAMES[1];
    let once = true;
    ctx.set_active(Some(run_id.to_owned()), Some(name.to_owned()))
        .await;

    let input = serde_json::to_vec(&serde_json::json!({
        "customer": order.customer,
        "amount_cents": order.price_cents,
    }))
    .ok();

    match begin(ctx, lease, pos, name, once, input).await {
        Ok(BeginStepResponse::Run { attempt, .. }) => {
            ctx.push_trace(
                run_id,
                trace(
                    pos,
                    name,
                    once,
                    execution,
                    Some(attempt),
                    StepTraceKind::Started,
                    format!(
                        "Authorizing {} (once=true)",
                        format_cents(order.price_cents)
                    ),
                ),
            )
            .await;

            // Check the one-shot crash trigger after opening the `once` step in the ledger.
            let should_crash = {
                let mut faults = ctx.faults.lock().await;
                if faults.crash_on_charge_once {
                    faults.crash_on_charge_once = false;
                    true
                } else {
                    false
                }
            };
            if should_crash {
                ctx.push_trace(
                    run_id,
                    trace(
                        pos,
                        name,
                        once,
                        execution,
                        Some(attempt),
                        StepTraceKind::Crashed,
                        "Worker crashed after begin_step(once=true); outcome is unknown",
                    ),
                )
                .await;
                ctx.set_notice(format!(
                    "Simulated crash mid-`charge_payment` (once=true) on run {}. \
                     Restart the worker: after the {LEASE_SECONDS}s lease expires, the engine \
                     will refuse to double-charge with `ironflowx.unknown_outcome`.",
                    short_id(run_id)
                ))
                .await;
                return StepFlow::Crash;
            }

            if !sleep_or_cancel(ctx.delays.charge, &ctx.stop).await {
                return StepFlow::Stop;
            }

            let receipt = PaymentReceipt {
                receipt_id: format!("pay_{}", short_id(run_id)),
                charged_cents: order.price_cents,
            };
            complete_typed(
                ctx,
                run_id,
                execution,
                attempt,
                lease,
                pos,
                name,
                once,
                &receipt,
                format!(
                    "Charged {} ({})",
                    format_cents(receipt.charged_cents),
                    receipt.receipt_id
                ),
            )
            .await
        }
        Ok(BeginStepResponse::Completed { output }) => {
            replayed_typed(ctx, run_id, execution, pos, name, once, &output).await
        }
        Ok(BeginStepResponse::Failed { error }) => {
            fail_run_from_step(ctx, run_id, execution, lease, pos, name, once, &error).await;
            StepFlow::Stop
        }
        // No step here sleeps, and a sleep would end the execution too.
        Ok(BeginStepResponse::Ended(_) | BeginStepResponse::Sleeping { .. }) => StepFlow::Stop,
        Err(err) => {
            log_op_error(ctx.worker_id, "begin_step(charge_payment)", &err);
            StepFlow::Stop
        }
    }
}

async fn run_brew_step(
    ctx: &WorkerCtx,
    run_id: &str,
    execution: u32,
    lease: &str,
    order: &ValidatedOrder,
) -> StepFlow<BrewedDrink> {
    let pos = 3;
    let name = STEP_NAMES[2];
    ctx.set_active(Some(run_id.to_owned()), Some(name.to_owned()))
        .await;

    let input = serde_json::to_vec(&serde_json::json!({
        "drink": order.drink,
        "size": order.size,
    }))
    .ok();

    match begin(ctx, lease, pos, name, false, input).await {
        Ok(BeginStepResponse::Run { attempt, .. }) => {
            ctx.push_trace(
                run_id,
                trace(
                    pos,
                    name,
                    false,
                    execution,
                    Some(attempt),
                    StepTraceKind::Started,
                    format!("Brewing {} (attempt #{attempt})", order.drink),
                ),
            )
            .await;

            if !sleep_or_cancel(ctx.delays.brew, &ctx.stop).await {
                return StepFlow::Stop;
            }

            let mode = ctx.faults.lock().await.espresso_mode;
            let should_fail = matches!(mode, EspressoMode::Broken)
                || (matches!(mode, EspressoMode::Flaky) && attempt == 1);

            if should_fail {
                let fail_res = ctx
                    .client
                    .fail_step(
                        &ctx.call,
                        FailStepRequest {
                            lease: lease.to_owned(),
                            position: pos,
                            code: Some("coffee.pressure_drop".to_owned()),
                            message: "espresso machine pressure dropped mid-pull".to_owned(),
                            final_failure: false,
                            retry_after_seconds: None,
                        },
                    )
                    .await;

                match fail_res {
                    Ok(FailStepResponse::Retry { due_at }) => {
                        ctx.push_trace(
                            run_id,
                            trace(
                                pos,
                                name,
                                false,
                                execution,
                                Some(attempt),
                                StepTraceKind::Retrying,
                                format!(
                                    "Attempt #{attempt} failed (pressure drop); retry scheduled at {}",
                                    due_at.as_millis()
                                ),
                            ),
                        )
                        .await;
                        return StepFlow::Stop;
                    }
                    Ok(FailStepResponse::Failed { error }) => {
                        fail_run_from_step(ctx, run_id, execution, lease, pos, name, false, &error)
                            .await;
                        return StepFlow::Stop;
                    }
                    Ok(FailStepResponse::Completed { output }) => {
                        return replayed_typed(ctx, run_id, execution, pos, name, false, &output)
                            .await;
                    }
                    Err(err) => {
                        log_op_error(ctx.worker_id, "fail_step(brew_drink)", &err);
                        return StepFlow::Stop;
                    }
                }
            }

            let brewed = BrewedDrink {
                drink: order.drink.clone(),
                size: order.size.clone(),
                attempt,
                notes: if attempt > 1 {
                    format!("Pulled cleanly on retry attempt #{attempt}")
                } else {
                    "Pulled cleanly on first try".to_owned()
                },
            };
            complete_typed(
                ctx,
                run_id,
                execution,
                attempt,
                lease,
                pos,
                name,
                false,
                &brewed,
                brewed.notes.clone(),
            )
            .await
        }
        Ok(BeginStepResponse::Completed { output }) => {
            replayed_typed(ctx, run_id, execution, pos, name, false, &output).await
        }
        Ok(BeginStepResponse::Failed { error }) => {
            fail_run_from_step(ctx, run_id, execution, lease, pos, name, false, &error).await;
            StepFlow::Stop
        }
        // No step here sleeps, and a sleep would end the execution too.
        Ok(BeginStepResponse::Ended(_) | BeginStepResponse::Sleeping { .. }) => StepFlow::Stop,
        Err(err) => {
            log_op_error(ctx.worker_id, "begin_step(brew_drink)", &err);
            StepFlow::Stop
        }
    }
}

async fn run_serve_step(
    ctx: &WorkerCtx,
    run_id: &str,
    execution: u32,
    lease: &str,
    order: &ValidatedOrder,
    receipt: &PaymentReceipt,
    brewed: &BrewedDrink,
) -> StepFlow<ServedReceipt> {
    let pos = 4;
    let name = STEP_NAMES[3];
    ctx.set_active(Some(run_id.to_owned()), Some(name.to_owned()))
        .await;

    let input = serde_json::to_vec(&serde_json::json!({
        "customer": order.customer,
        "drink": brewed.drink,
    }))
    .ok();

    match begin(ctx, lease, pos, name, false, input).await {
        Ok(BeginStepResponse::Run { attempt, .. }) => {
            ctx.push_trace(
                run_id,
                trace(
                    pos,
                    name,
                    false,
                    execution,
                    Some(attempt),
                    StepTraceKind::Started,
                    format!("Calling {} at the pickup counter", order.customer),
                ),
            )
            .await;
            if !sleep_or_cancel(ctx.delays.serve, &ctx.stop).await {
                return StepFlow::Stop;
            }

            let served = ServedReceipt {
                customer: order.customer.clone(),
                drink: order.drink.clone(),
                size: order.size.clone(),
                total_cents: receipt.charged_cents,
                receipt_id: receipt.receipt_id.clone(),
                served_by_worker: ctx.worker_id,
            };
            complete_typed(
                ctx,
                run_id,
                execution,
                attempt,
                lease,
                pos,
                name,
                false,
                &served,
                format!("Served {} to {}", served.drink, served.customer),
            )
            .await
        }
        Ok(BeginStepResponse::Completed { output }) => {
            replayed_typed(ctx, run_id, execution, pos, name, false, &output).await
        }
        Ok(BeginStepResponse::Failed { error }) => {
            fail_run_from_step(ctx, run_id, execution, lease, pos, name, false, &error).await;
            StepFlow::Stop
        }
        // No step here sleeps, and a sleep would end the execution too.
        Ok(BeginStepResponse::Ended(_) | BeginStepResponse::Sleeping { .. }) => StepFlow::Stop,
        Err(err) => {
            log_op_error(ctx.worker_id, "begin_step(serve_order)", &err);
            StepFlow::Stop
        }
    }
}

async fn begin(
    ctx: &WorkerCtx,
    lease: &str,
    position: u32,
    name: &str,
    once: bool,
    input: Option<Vec<u8>>,
) -> Result<BeginStepResponse, OpError> {
    ctx.client
        .begin_step(
            &ctx.call,
            BeginStepRequest {
                lease: lease.to_owned(),
                position,
                name: name.to_owned(),
                once,
                input,
                sleep_seconds: None,
                sleep_until: None,
                timeout_seconds: None,
            },
        )
        .await
}

#[allow(clippy::too_many_arguments)]
async fn complete_typed<T: Serialize + for<'de> Deserialize<'de>>(
    ctx: &WorkerCtx,
    run_id: &str,
    execution: u32,
    attempt: u32,
    lease: &str,
    position: u32,
    name: &str,
    once: bool,
    value: &T,
    detail: String,
) -> StepFlow<T> {
    let encoded = serde_json::to_vec(value).ok();
    match ctx
        .client
        .complete_step(
            &ctx.call,
            CompleteStepRequest {
                lease: lease.to_owned(),
                position,
                output: encoded,
            },
        )
        .await
    {
        Ok(CompleteStepResponse::Completed { output }) => {
            ctx.push_trace(
                run_id,
                trace(
                    position,
                    name,
                    once,
                    execution,
                    Some(attempt),
                    StepTraceKind::Executed,
                    detail,
                ),
            )
            .await;
            match serde_json::from_slice(&output) {
                Ok(parsed) => StepFlow::Value(parsed),
                Err(_) => StepFlow::Stop,
            }
        }
        Ok(CompleteStepResponse::Failed { error }) => {
            fail_run_from_step(ctx, run_id, execution, lease, position, name, once, &error).await;
            StepFlow::Stop
        }
        Err(err) => {
            log_op_error(ctx.worker_id, "complete_step", &err);
            StepFlow::Stop
        }
    }
}

async fn replayed_typed<T: for<'de> Deserialize<'de>>(
    ctx: &WorkerCtx,
    run_id: &str,
    execution: u32,
    position: u32,
    name: &str,
    once: bool,
    output: &[u8],
) -> StepFlow<T> {
    ctx.push_trace(
        run_id,
        trace(
            position,
            name,
            once,
            execution,
            None,
            StepTraceKind::Replayed,
            "Replayed saved output from ledger (skipped re-execution)",
        ),
    )
    .await;
    match serde_json::from_slice(output) {
        Ok(parsed) => StepFlow::Value(parsed),
        Err(_) => StepFlow::Stop,
    }
}

#[allow(clippy::too_many_arguments)]
async fn fail_run_from_step(
    ctx: &WorkerCtx,
    run_id: &str,
    execution: u32,
    lease: &str,
    position: u32,
    name: &str,
    once: bool,
    error: &RunError,
) {
    let code = error.code.as_deref().unwrap_or("error");
    ctx.push_trace(
        run_id,
        trace(
            position,
            name,
            once,
            execution,
            None,
            StepTraceKind::Failed,
            format!("{code}: {}", error.message),
        ),
    )
    .await;
    if let Err(err) = ctx
        .client
        .fail_run(
            &ctx.call,
            FailRunRequest {
                lease: lease.to_owned(),
                failed_step: Some(position),
                ..FailRunRequest::default()
            },
        )
        .await
    {
        log_op_error(ctx.worker_id, "fail_run", &err);
    }
}

fn parse_order(claim: &Claim) -> Result<OrderPayload, String> {
    let raw = claim
        .event
        .as_ref()
        .map(|ev| ev.data.as_slice())
        .or(claim.input.as_deref())
        .ok_or_else(|| "order payload is missing".to_owned())?;
    if raw.len() > limits::MAX_STEP_INPUT_BYTES {
        return Err(format!(
            "order payload exceeds {} byte step input limit",
            limits::MAX_STEP_INPUT_BYTES
        ));
    }
    let order: OrderPayload = serde_json::from_slice(raw).map_err(|err| {
        truncate_utf8(
            &format!("invalid order payload JSON: {err}"),
            MAX_ERROR_MESSAGE_BYTES,
        )
    })?;
    validate_order_payload(order)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes.saturating_sub(3);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

fn drink_price_cents(drink: &str, size: &str) -> u32 {
    let base = match drink.to_ascii_lowercase().as_str() {
        "espresso" => 350,
        "americano" => 400,
        "cold brew" => 450,
        "cappuccino" => 475,
        "latte" | "oat latte" => 525,
        "matcha" | "matcha latte" => 575,
        _ => 450,
    };
    let size_bump = match size.to_ascii_lowercase().as_str() {
        "small" => 0,
        "large" => 100,
        _ => 50,
    };
    base + size_bump
}

fn format_cents(cents: u32) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn short_id(id: &str) -> &str {
    id.get(id.len().saturating_sub(8)..).unwrap_or(id)
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn trace(
    position: u32,
    name: &str,
    once: bool,
    execution: u32,
    attempt: Option<u32>,
    kind: StepTraceKind,
    detail: impl Into<String>,
) -> StepTrace {
    StepTrace {
        position,
        name: name.to_owned(),
        once,
        execution,
        attempt,
        kind,
        detail: detail.into(),
        at_ms: now_millis(),
    }
}

/// Sleeps for `delay`, returning `false` if cancelled before finishing.
async fn sleep_or_cancel(delay: Duration, stop: &CancellationToken) -> bool {
    tokio::select! {
        biased;
        () = stop.cancelled() => false,
        () = tokio::time::sleep(delay) => true,
    }
}

fn log_op_error(worker_id: u32, op: &str, err: &OpError) {
    if err.kind == ErrorKind::Conflict {
        tracing::info!(
            worker = worker_id,
            op,
            error = %err,
            "lease superseded by a newer execution"
        );
    } else {
        tracing::warn!(worker = worker_id, op, error = %err, "operation failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_store_evicts_oldest_runs_past_cap() {
        let mut store = TraceStore::default();
        for idx in 0..(MAX_TRACED_RUNS + 5) {
            let id = format!("run-{idx}");
            store.push(
                &id,
                trace(
                    1,
                    "validate_order",
                    false,
                    1,
                    Some(1),
                    StepTraceKind::Executed,
                    "ok",
                ),
            );
        }
        let snap = store.snapshot();
        assert_eq!(snap.len(), MAX_TRACED_RUNS);
        assert!(!snap.contains_key("run-0"));
        assert!(!snap.contains_key("run-4"));
        assert!(snap.contains_key("run-5"));
        assert!(snap.contains_key(&format!("run-{}", MAX_TRACED_RUNS + 4)));
    }
}
