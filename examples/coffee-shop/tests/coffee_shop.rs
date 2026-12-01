//! End-to-end integration tests for the Coffee Shop visual runs example.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use coffee_shop::web::{RunView, ShopState};
use coffee_shop::workflow::{
    EspressoMode, FaultState, ORDER_PLACED_EVENT, OrderPayload, RetryPolicy, StepDelays,
    StepTraceKind,
};
use coffee_shop::{CoffeeShop, Config};
use ironflowx::proto::{EmitRequest, Operations};
use tempfile::TempDir;

fn test_config(dir: &TempDir) -> Config {
    Config {
        data_dir: dir.path().to_path_buf(),
        listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        retry_policy: RetryPolicy::fast(),
        delays: StepDelays::fast(),
        start_worker: true,
    }
}

async fn emit_order(
    shop: &CoffeeShop,
    customer: &str,
    drink: &str,
    size: &str,
    idempotency_key: Option<&str>,
) -> (String, bool) {
    let payload = OrderPayload {
        customer: customer.to_owned(),
        drink: drink.to_owned(),
        size: size.to_owned(),
    };
    let emitted = shop
        .client()
        .emit(
            shop.call(),
            EmitRequest {
                name: ORDER_PLACED_EVENT.to_owned(),
                data: Some(serde_json::to_vec(&payload).expect("serialize order")),
                idempotency_key: idempotency_key.map(str::to_owned),
                ..EmitRequest::default()
            },
        )
        .await
        .expect("emit order.placed");
    (emitted.event_id.to_string(), emitted.duplicate)
}

async fn wait_for_state(
    shop: &CoffeeShop,
    timeout: Duration,
    mut pred: impl FnMut(&ShopState) -> bool,
) -> ShopState {
    let deadline = Instant::now() + timeout;
    loop {
        let state = shop.snapshot().await.expect("collect shop state");
        if pred(&state) {
            return state;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for shop state; last runs={:?}, worker={:?}",
            state.runs,
            state.worker
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn only_run(state: &ShopState) -> &RunView {
    assert_eq!(state.runs.len(), 1, "expected exactly one run");
    &state.runs[0]
}

#[tokio::test]
async fn happy_path_completes_order_and_deduplicates_idempotency_key() {
    let dir = TempDir::new().expect("temp dir");
    let shop = CoffeeShop::start(test_config(&dir))
        .await
        .expect("start coffee shop");

    let (first_id, first_dup) = emit_order(&shop, "Ada", "Latte", "Large", Some("ord-1")).await;
    assert!(!first_dup);
    let (second_id, second_dup) = emit_order(&shop, "Ada", "Latte", "Large", Some("ord-1")).await;
    assert!(second_dup);
    assert_eq!(first_id, second_id);

    let state = wait_for_state(&shop, Duration::from_secs(5), |s| {
        s.runs.len() == 1 && s.runs[0].status == "completed"
    })
    .await;

    let run = only_run(&state);
    assert_eq!(run.status, "completed");
    assert_eq!(run.execution, 1);
    assert_eq!(run.steps, 4);
    assert_eq!(run.lost_leases, 0);
    assert_eq!(run.event_id.as_deref(), Some(first_id.as_str()));

    let output = run.output.as_ref().expect("completed receipt output");
    assert_eq!(output["customer"], "Ada");
    assert_eq!(output["drink"], "Latte");
    assert_eq!(output["size"], "Large");
    assert_eq!(output["total_cents"], 625);

    let event_names: Vec<&str> = state.events.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(event_names, vec!["ironflowx.run.completed", "order.placed"]);

    shop.shutdown().await.expect("clean shutdown");
}

#[tokio::test]
async fn flaky_brew_retries_and_replays_completed_steps() {
    let dir = TempDir::new().expect("temp dir");
    let shop = CoffeeShop::start(test_config(&dir))
        .await
        .expect("start coffee shop");

    shop.worker()
        .set_faults(FaultState {
            espresso_mode: EspressoMode::Flaky,
            crash_on_charge_once: false,
        })
        .await;

    emit_order(&shop, "Grace", "Espresso", "Small", None).await;

    let state = wait_for_state(&shop, Duration::from_secs(8), |s| {
        s.runs.len() == 1 && s.runs[0].status == "completed"
    })
    .await;

    let run = only_run(&state);
    assert_eq!(run.execution, 2);
    assert_eq!(run.steps, 4);
    assert_eq!(run.lost_leases, 0);

    assert!(
        run.traces.iter().any(|t| t.name == "brew_drink"
            && t.execution == 1
            && t.attempt == Some(1)
            && t.kind == StepTraceKind::Retrying),
        "expected brew_drink attempt 1 to schedule a retry; traces={:?}",
        run.traces
    );
    assert!(
        run.traces.iter().any(|t| t.name == "validate_order"
            && t.execution == 2
            && t.kind == StepTraceKind::Replayed),
        "expected validate_order to replay on exec 2"
    );
    assert!(
        run.traces.iter().any(|t| t.name == "charge_payment"
            && t.execution == 2
            && t.kind == StepTraceKind::Replayed),
        "expected charge_payment (once) to replay without double-charging on exec 2"
    );
    assert!(
        run.traces.iter().any(|t| t.name == "brew_drink"
            && t.execution == 2
            && t.attempt == Some(2)
            && t.kind == StepTraceKind::Executed),
        "expected brew_drink to succeed on attempt 2"
    );

    shop.shutdown().await.expect("clean shutdown");
}

#[tokio::test]
async fn broken_brew_exhausts_attempts_and_emits_run_failed() {
    let dir = TempDir::new().expect("temp dir");
    let shop = CoffeeShop::start(test_config(&dir))
        .await
        .expect("start coffee shop");

    shop.worker()
        .set_faults(FaultState {
            espresso_mode: EspressoMode::Broken,
            crash_on_charge_once: false,
        })
        .await;

    emit_order(&shop, "Alan", "Matcha", "Medium", None).await;

    let state = wait_for_state(&shop, Duration::from_secs(12), |s| {
        s.runs.len() == 1 && s.runs[0].status == "failed"
    })
    .await;

    let run = only_run(&state);
    assert_eq!(run.execution, 3);
    let err = run.error.as_ref().expect("failed run error");
    assert_eq!(err.code.as_deref(), Some("coffee.pressure_drop"));
    assert_eq!(err.step_position, Some(3));
    assert_eq!(err.step_name.as_deref(), Some("brew_drink"));

    assert!(
        state
            .events
            .iter()
            .any(|e| e.name == "ironflowx.run.failed"),
        "expected engine to emit ironflowx.run.failed"
    );

    shop.shutdown().await.expect("clean shutdown");
}

#[tokio::test]
async fn crash_mid_charge_once_fails_with_unknown_outcome_after_lease_expiry() {
    let dir = TempDir::new().expect("temp dir");
    let shop = CoffeeShop::start(test_config(&dir))
        .await
        .expect("start coffee shop");

    shop.worker()
        .set_faults(FaultState {
            espresso_mode: EspressoMode::Healthy,
            crash_on_charge_once: true,
        })
        .await;

    emit_order(&shop, "Lin", "Cappuccino", "Medium", None).await;

    // Wait for the simulated crash right after opening `charge_payment` (`once: true`).
    let crashed = wait_for_state(&shop, Duration::from_secs(5), |s| {
        !s.worker.running
            && s.runs.len() == 1
            && s.runs[0].status == "running"
            && s.runs[0].open_step.as_deref() == Some("charge_payment")
    })
    .await;
    assert!(!crashed.faults.crash_on_charge_once);

    // Restart the worker; once the 10-second lease expires it reclaims and hits `unknown_outcome`.
    shop.worker().start().await;

    let finished = wait_for_state(&shop, Duration::from_secs(16), |s| {
        s.runs.len() == 1 && s.runs[0].status == "failed"
    })
    .await;

    let run = only_run(&finished);
    assert_eq!(run.execution, 2);
    // Reclaiming after lease expiry incremented `lost_leases`, then the recorded step failure
    // outcome (`ironflowx.unknown_outcome`) reset the consecutive lost-lease counter to 0.
    assert_eq!(run.lost_leases, 0);
    let err = run.error.as_ref().expect("unknown_outcome error");
    assert_eq!(err.code.as_deref(), Some("ironflowx.unknown_outcome"));
    assert_eq!(err.step_position, Some(2));
    assert_eq!(err.step_name.as_deref(), Some("charge_payment"));
    assert!(
        finished
            .events
            .iter()
            .any(|e| e.name == "ironflowx.run.failed")
    );

    shop.shutdown().await.expect("clean shutdown");
}

#[tokio::test]
async fn durable_runs_and_events_survive_restart() {
    let dir = TempDir::new().expect("temp dir");
    let shop = CoffeeShop::start(test_config(&dir))
        .await
        .expect("start coffee shop");

    let (event_id, _) = emit_order(&shop, "Maya", "Cold Brew", "Large", None).await;
    let before = wait_for_state(&shop, Duration::from_secs(5), |s| {
        s.runs.len() == 1 && s.runs[0].status == "completed"
    })
    .await;
    let run_id = only_run(&before).run_id.clone();
    shop.shutdown().await.expect("first shutdown");

    // Reopen on the same data directory and verify durable state from the ledger.
    let reopened = CoffeeShop::start(test_config(&dir))
        .await
        .expect("reopen coffee shop");
    let after = reopened.snapshot().await.expect("snapshot after restart");
    let run = only_run(&after);
    assert_eq!(run.run_id, run_id);
    assert_eq!(run.status, "completed");
    assert_eq!(run.event_id.as_deref(), Some(event_id.as_str()));
    assert_eq!(
        run.order.as_ref().map(|o| o.customer.as_str()),
        Some("Maya")
    );
    assert_eq!(
        run.output.as_ref().and_then(|v| v["total_cents"].as_u64()),
        Some(550)
    );
    assert_eq!(after.events.len(), 2);

    reopened.shutdown().await.expect("second shutdown");
}

#[tokio::test]
async fn wildcard_listen_binds_lan_and_uses_loopback_for_client() {
    let dir = TempDir::new().expect("temp dir");
    let mut cfg = test_config(&dir);
    cfg.listen_addr = SocketAddr::from(([0, 0, 0, 0], 0));
    let shop = CoffeeShop::start(cfg)
        .await
        .expect("start coffee shop on 0.0.0.0");

    assert!(shop.addr().ip().is_unspecified());
    assert_eq!(
        shop.url(),
        format!("http://127.0.0.1:{}", shop.addr().port())
    );

    emit_order(&shop, "Sam", "Espresso", "Small", None).await;
    let state = wait_for_state(&shop, Duration::from_secs(5), |s| {
        s.runs.len() == 1 && s.runs[0].status == "completed"
    })
    .await;
    assert_eq!(only_run(&state).status, "completed");

    shop.shutdown().await.expect("clean shutdown");
}
