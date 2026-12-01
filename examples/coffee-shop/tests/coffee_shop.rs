//! End-to-end integration tests for the Coffee Shop visual runs example.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use coffee_shop::web::{RunView, ShopState};
use coffee_shop::workflow::{
    EspressoMode, FaultPatch, FaultState, LEASE_SECONDS, MAX_ORDER_FIELD_BYTES, ORDER_PLACED_EVENT,
    OrderPayload, RetryPolicy, StepDelays, StepTraceKind,
};
use coffee_shop::{CoffeeShop, Config, reset_data_dir};
use ironflowx::core::limits::MAX_STEP_INPUT_BYTES;
use ironflowx::proto::{EmitRequest, Operations, RevokeKeyRequest, WhoamiRequest};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn test_config(dir: &TempDir) -> Config {
    Config {
        data_dir: dir.path().join("shop"),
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

async fn http_request_status(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> u16 {
    let connect_addr = if addr.ip().is_unspecified() {
        SocketAddr::from(([127, 0, 0, 1], addr.port()))
    } else {
        addr
    };
    let mut stream = TcpStream::connect(connect_addr)
        .await
        .expect("connect to HTTP server");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("x-coffee-token: {t}\r\n"));
    }
    if let Some(b) = body {
        req.push_str("content-type: application/json\r\n");
        req.push_str(&format!("content-length: {}\r\n\r\n{b}", b.len()));
    } else {
        req.push_str("\r\n");
    }
    stream.write_all(req.as_bytes()).await.expect("write HTTP");

    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read HTTP");
    let first_line = String::from_utf8_lossy(&buf)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    first_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("unexpected HTTP status line: {first_line:?}"))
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
    assert!(shop.api_token().is_none(), "loopback bind needs no token");
    assert_eq!(
        http_request_status(shop.addr(), "GET", "/api/state", None, None).await,
        200
    );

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
async fn malformed_and_oversized_order_events_fail_on_exec_1_without_charging() {
    let dir = TempDir::new().expect("temp dir");
    let shop = CoffeeShop::start(test_config(&dir))
        .await
        .expect("start coffee shop");

    // 1. HTTP admission rejects oversized order fields with 400.
    let too_long = "x".repeat(MAX_ORDER_FIELD_BYTES + 1);
    let bad_http_body = serde_json::json!({
        "customer": too_long,
        "drink": "Latte",
        "size": "Medium"
    })
    .to_string();
    assert_eq!(
        http_request_status(
            shop.addr(),
            "POST",
            "/api/orders",
            None,
            Some(&bad_http_body)
        )
        .await,
        400
    );

    // 2. Ordinary malformed JSON object.
    shop.client()
        .emit(
            shop.call(),
            EmitRequest {
                name: ORDER_PLACED_EVENT.to_owned(),
                data: Some(br#"{"unexpected":true}"#.to_vec()),
                ..EmitRequest::default()
            },
        )
        .await
        .expect("emit malformed object");

    // 3. 8,200-char JSON string (serde diagnostic would exceed engine's 8,192-byte error cap
    //    if not bounded).
    let long_json_str = format!("\"{}\"", "a".repeat(8_200));
    shop.client()
        .emit(
            shop.call(),
            EmitRequest {
                name: ORDER_PLACED_EVENT.to_owned(),
                data: Some(long_json_str.into_bytes()),
                ..EmitRequest::default()
            },
        )
        .await
        .expect("emit 8200-char string");

    // 4. Valid-JSON order larger than MAX_STEP_INPUT_BYTES (65,537 bytes).
    let huge_customer = "c".repeat(MAX_STEP_INPUT_BYTES + 1);
    let huge_order = serde_json::to_vec(&OrderPayload {
        customer: huge_customer,
        drink: "Latte".to_owned(),
        size: "Medium".to_owned(),
    })
    .expect("serialize huge order");
    assert!(huge_order.len() > MAX_STEP_INPUT_BYTES);
    shop.client()
        .emit(
            shop.call(),
            EmitRequest {
                name: ORDER_PLACED_EVENT.to_owned(),
                data: Some(huge_order),
                ..EmitRequest::default()
            },
        )
        .await
        .expect("emit oversized order");

    let state = wait_for_state(&shop, Duration::from_secs(6), |s| {
        s.runs.len() == 3 && s.runs.iter().all(|r| r.status == "failed")
    })
    .await;

    for run in &state.runs {
        assert_eq!(run.execution, 1, "bad run must fail on exec 1: {run:?}");
        assert_eq!(run.steps, 0, "must fail before starting any step: {run:?}");
        let err = run.error.as_ref().expect("invalid order error");
        assert_eq!(err.code.as_deref(), Some("coffee.invalid_order"));
        assert_eq!(err.step_position, None);
    }
    let failed_events = state
        .events
        .iter()
        .filter(|e| e.name == "ironflowx.run.failed")
        .count();
    assert_eq!(failed_events, 3);

    shop.shutdown().await.expect("clean shutdown");
}

#[tokio::test]
async fn graceful_stop_mid_step_blocks_completion_and_subsequent_starts() {
    let dir = TempDir::new().expect("temp dir");
    let mut cfg = test_config(&dir);
    cfg.delays = StepDelays {
        validate: Duration::from_millis(10),
        charge: Duration::from_millis(10),
        brew: Duration::from_secs(30),
        serve: Duration::from_millis(10),
    };
    let shop = CoffeeShop::start(cfg).await.expect("start coffee shop");

    emit_order(&shop, "Nora", "Latte", "Medium", None).await;

    wait_for_state(&shop, Duration::from_secs(5), |s| {
        s.runs.len() == 1
            && s.runs[0].status == "running"
            && s.runs[0].open_step.as_deref() == Some("brew_drink")
    })
    .await;

    shop.worker().graceful_stop().await;
    let restarted = shop.worker().start().await;
    assert!(
        !restarted.running,
        "worker must refuse new starts once graceful shutdown has begun"
    );

    let after = shop.snapshot().await.expect("snapshot after stop");
    let run = only_run(&after);
    assert_eq!(run.status, "running");
    assert_eq!(run.open_step.as_deref(), Some("brew_drink"));
    assert_eq!(run.steps, 3);
    assert!(
        !run.traces
            .iter()
            .any(|t| t.name == "brew_drink" && t.kind == StepTraceKind::Executed),
        "cancelled brew_drink must not be recorded as executed"
    );

    shop.shutdown().await.expect("clean shutdown");
}

#[tokio::test]
async fn partial_fault_patch_preserves_unspecified_fields() {
    let dir = TempDir::new().expect("temp dir");
    let mut cfg = test_config(&dir);
    cfg.start_worker = false;
    let shop = CoffeeShop::start(cfg).await.expect("start coffee shop");

    let armed = shop
        .worker()
        .patch_faults(FaultPatch {
            espresso_mode: None,
            crash_on_charge_once: Some(true),
        })
        .await;
    assert_eq!(armed.espresso_mode, EspressoMode::Healthy);
    assert!(armed.crash_on_charge_once);

    let mode_only = shop
        .worker()
        .patch_faults(FaultPatch {
            espresso_mode: Some(EspressoMode::Flaky),
            crash_on_charge_once: None,
        })
        .await;
    assert_eq!(mode_only.espresso_mode, EspressoMode::Flaky);
    assert!(mode_only.crash_on_charge_once);

    let disarmed = shop
        .worker()
        .patch_faults(FaultPatch {
            espresso_mode: None,
            crash_on_charge_once: Some(false),
        })
        .await;
    assert_eq!(disarmed.espresso_mode, EspressoMode::Flaky);
    assert!(!disarmed.crash_on_charge_once);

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
    let lease_until_ms = only_run(&crashed)
        .lease_until_ms
        .expect("active lease deadline on crashed run");

    // Restart the worker; it must wait for `LEASE_SECONDS` expiry before reclaiming.
    shop.worker().start().await;

    let finished = wait_for_state(
        &shop,
        Duration::from_secs(u64::from(LEASE_SECONDS) + 6),
        |s| s.runs.len() == 1 && s.runs[0].status == "failed",
    )
    .await;

    let run = only_run(&finished);
    assert_eq!(run.execution, 2);
    assert!(
        run.traces.iter().any(|t| t.name == "charge_payment"
            && t.execution == 1
            && t.kind == StepTraceKind::Crashed),
        "expected crash trace on exec 1"
    );
    let exec2_replay = run
        .traces
        .iter()
        .find(|t| {
            t.name == "validate_order" && t.execution == 2 && t.kind == StepTraceKind::Replayed
        })
        .expect("expected validate_order replay trace on exec 2");
    assert!(
        exec2_replay.at_ms >= lease_until_ms,
        "exec 2 reclaimed before lease expired: replay_at={} < lease_until={lease_until_ms}",
        exec2_replay.at_ms
    );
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
async fn wildcard_listen_requires_lan_token_before_body_extraction() {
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
    let token = shop
        .api_token()
        .expect("non-loopback bind must require a session token")
        .to_owned();
    assert_eq!(
        http_request_status(shop.addr(), "GET", "/api/state", None, None).await,
        401,
        "unauthenticated LAN request to /api/state must be refused"
    );
    assert_eq!(
        http_request_status(shop.addr(), "GET", "/api/state", Some("wrong-token"), None).await,
        401
    );
    assert_eq!(
        http_request_status(shop.addr(), "POST", "/api/orders", None, Some("{not-json")).await,
        401,
        "unauthenticated malformed POST must return 401 before JSON extraction"
    );
    assert_eq!(
        http_request_status(shop.addr(), "GET", "/api/state", Some(&token), None).await,
        200
    );

    emit_order(&shop, "Sam", "Espresso", "Small", None).await;
    let state = wait_for_state(&shop, Duration::from_secs(5), |s| {
        s.runs.len() == 1 && s.runs[0].status == "completed"
    })
    .await;
    assert_eq!(only_run(&state).status, "completed");

    shop.shutdown().await.expect("clean shutdown");
}

#[tokio::test]
async fn reset_refuses_to_erase_running_instance_data_dir() {
    let parent = TempDir::new().expect("parent temp dir");
    let data_dir = parent.path().join("shop");
    let mut cfg = Config::with_data_dir(data_dir.clone());
    cfg.listen_addr = SocketAddr::from(([127, 0, 0, 1], 0));
    cfg.delays = StepDelays::fast();
    let shop = CoffeeShop::start(cfg).await.expect("start coffee shop");

    let err = reset_data_dir(&data_dir).expect_err("reset must fail while instance holds lock");
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    assert!(data_dir.join("seed").exists());

    shop.shutdown().await.expect("clean shutdown");
    reset_data_dir(&data_dir).expect("reset succeeds once instance is closed");
    assert!(!data_dir.exists());
}

#[tokio::test]
async fn revoked_persisted_seed_fails_fast_on_restart() {
    let dir = TempDir::new().expect("temp dir");
    let mut cfg = test_config(&dir);
    cfg.start_worker = false;
    let shop = CoffeeShop::start(cfg).await.expect("start coffee shop");

    let me = shop
        .client()
        .whoami(shop.call(), WhoamiRequest {})
        .await
        .expect("whoami");
    let key_id = me.key_id.expect("seed key id").to_string();
    shop.client()
        .revoke_key(shop.call(), RevokeKeyRequest { key_id })
        .await
        .expect("revoke persisted seed");
    shop.shutdown().await.expect("clean shutdown");

    let err = CoffeeShop::start(test_config(&dir))
        .await
        .err()
        .expect("startup with revoked seed must fail fast");
    assert!(
        err.to_string().contains("revoked"),
        "expected revoked-seed error, got: {err}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_non_private_dir_or_bad_seed_file() {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir_loose = TempDir::new().expect("temp dir");
    let loose_shop = dir_loose.path().join("shop");
    fs::create_dir(&loose_shop).expect("create loose dir");
    fs::set_permissions(&loose_shop, fs::Permissions::from_mode(0o755)).expect("chmod dir");
    let err = CoffeeShop::start(test_config(&dir_loose))
        .await
        .err()
        .expect("group/world-readable data_dir must be refused");
    assert!(
        err.to_string().contains("0700"),
        "expected mode 0700 refusal, got: {err}"
    );

    let dir_perm = TempDir::new().expect("temp dir");
    let perm_shop = dir_perm.path().join("shop");
    fs::create_dir(&perm_shop).expect("create private dir");
    fs::set_permissions(&perm_shop, fs::Permissions::from_mode(0o700)).expect("chmod dir");
    let seed_perm = perm_shop.join("seed");
    fs::write(&seed_perm, "not-a-private-seed").expect("write seed");
    fs::set_permissions(&seed_perm, fs::Permissions::from_mode(0o644)).expect("chmod");
    let err = CoffeeShop::start(test_config(&dir_perm))
        .await
        .err()
        .expect("world-readable seed must be refused");
    assert!(
        err.to_string().contains("0600"),
        "expected mode 0600 refusal, got: {err}"
    );

    let dir_link = TempDir::new().expect("temp dir");
    let link_shop = dir_link.path().join("shop");
    fs::create_dir(&link_shop).expect("create private dir");
    fs::set_permissions(&link_shop, fs::Permissions::from_mode(0o700)).expect("chmod dir");
    let target = dir_link.path().join("real-seed");
    fs::write(&target, "real").expect("write target");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).expect("chmod");
    symlink(&target, link_shop.join("seed")).expect("symlink seed");
    let err = CoffeeShop::start(test_config(&dir_link))
        .await
        .err()
        .expect("symlinked seed must be refused");
    assert!(
        err.to_string().contains("symlink"),
        "expected symlink refusal, got: {err}"
    );
}
