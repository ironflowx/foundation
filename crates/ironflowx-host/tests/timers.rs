//! The timer driver as `serve` runs it: a served engine on the machine's clock fires a run timeout
//! with no call (TMR-7), and a drain ends the driver, which `serve` joins before it closes the
//! engine.

mod common;

use std::net::TcpListener;
use std::time::Duration;

use axum::Router;
use common::ClockWatch;
use ironflowx_host::{Mounts, ServeHandle, serve};
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{
    Call, Client, GetRunRequest, ListEventsRequest, Operations, PutFunctionRequest, RunStatus,
    StartRunRequest,
};
use tokio::time::timeout;

/// Serves a fresh engine on the machine's clock: the handle, a client and the bootstrap call.
async fn served(dir: &std::path::Path) -> (ServeHandle, Client, Call) {
    let opened = Engine::open(dir, HostClock, None).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = serve(
        opened.engine,
        listener,
        Router::new(),
        Mounts::default(),
        Duration::from_secs(5),
    )
    .unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    (handle, Client::new(&url).unwrap(), admin)
}

/// TMR-7: a run with a 1 s run timeout, then no call until well past its deadline. The one read
/// finds it failed by the driver within a second of the deadline, never before it.
#[tokio::test]
async fn a_served_engine_fires_a_run_timeout_with_no_call() {
    let dir = tempfile::tempdir().unwrap();
    let (handle, client, admin) = served(dir.path()).await;
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        run_timeout_seconds: Some(1),
        ..PutFunctionRequest::default()
    };
    client.put_function(&admin, put).await.unwrap();
    let start = StartRunRequest {
        function: "charge".into(),
        ..StartRunRequest::default()
    };
    let run_id = client.start_run(&admin, start).await.unwrap().run_id;
    // Created before this, so its deadline is at most 1 s from here: the read is 2.5 s past it.
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    let get = GetRunRequest {
        run_id: run_id.to_string(),
        ..GetRunRequest::default()
    };
    let run = client.get_run(&admin, get).await.unwrap();
    let code = run.error.as_ref().and_then(|e| e.code.as_deref());
    assert_eq!(
        (run.status, code),
        (RunStatus::Failed, Some("ironflowx.run_timed_out"))
    );
    let deadline = run.deadline.expect("a deadline").as_millis();
    let late = run.ended_at.expect("ended").as_millis() - deadline;
    assert!(
        (0..1_000).contains(&late),
        "fired {late} ms after its deadline"
    );
    handle.close().await.unwrap();
}

/// On one thread the server task runs on from the drain to the engine's close without yielding,
/// so the driver still holds the engine there unless `serve` joins it first: the close would
/// panic. A driver that missed the drain would hold the close up for its 5 s wake.
#[tokio::test]
async fn a_drain_ends_the_driver_and_serve_joins_it_before_the_engine_closes() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ClockWatch::default();
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    // Read once, so the bootstrap's commits are folded: a later fold would wake the driver again.
    let list = ListEventsRequest::default();
    opened.engine.list_events(&admin, list).await.unwrap();
    // The driver reads it twice as it starts, for the next deadline and to compare it, then waits.
    let waiting = clock.after(2);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mounts = Mounts::default();
    let handle = serve(
        opened.engine,
        listener,
        Router::new(),
        mounts,
        Duration::from_secs(5),
    );
    let handle = handle.unwrap();
    timeout(Duration::from_secs(2), waiting)
        .await
        .expect("the driver waits")
        .unwrap();
    let closed = timeout(Duration::from_secs(2), handle.close()).await;
    closed.expect("the close ended").expect("the server joined");
    // Closed: the directory opens again.
    let reopened = Engine::open(dir.path(), HostClock, None).await.unwrap();
    reopened.engine.close().await;
}
