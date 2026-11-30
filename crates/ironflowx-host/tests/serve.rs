use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use axum::{Router, routing::get};
use hyper_util::rt::{TokioExecutor, TokioIo};
use ironflowx_core::ErrorKind;
use ironflowx_host::{Mounts, serve};
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{Call, ClaimRunRequest, Client, Operations};
use tokio::sync::oneshot;
use tokio::time::timeout;

mod common;
use common::ClockWatch;

const WATCHDOG: Duration = Duration::from_secs(5);

#[tokio::test]
async fn deadline_cancels_an_http2_handler_before_close_returns() {
    let directory = tempfile::tempdir().unwrap();
    let opened = Engine::open(directory.path(), HostClock, None)
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (entered, waiting) = oneshot::channel();
    let (held, mut dropped) = oneshot::channel::<()>();
    let state = Arc::new(Mutex::new(Some((entered, held))));
    let router = Router::new().route(
        "/hold",
        get(move || {
            let (entered, held) = state.lock().unwrap().take().unwrap();
            async move {
                entered.send(()).unwrap();
                std::future::pending::<()>().await;
                drop(held);
            }
        }),
    );
    let server = serve(
        opened.engine,
        listener,
        router,
        Mounts::default(),
        Duration::ZERO,
    )
    .unwrap();

    timeout(WATCHDOG, async {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut http, connection) = hyper::client::conn::http2::handshake::<_, _, Body>(
            TokioExecutor::new(),
            TokioIo::new(stream),
        )
        .await
        .unwrap();
        tokio::spawn(connection);
        let request = Request::get(format!("http://{address}/hold"))
            .body(Body::empty())
            .unwrap();
        let call = tokio::spawn(async move { http.send_request(request).await });
        waiting.await.unwrap();

        server.drain();
        server.close().await.unwrap();
        assert_eq!(
            dropped.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        assert!(call.await.unwrap().is_err());
        Engine::open(directory.path(), HostClock, None)
            .await
            .unwrap()
            .engine
            .close()
            .await;
    })
    .await
    .expect("deadline, handler cancellation and close finished");
}

#[tokio::test]
async fn drain_lets_an_in_flight_claim_return_the_stopping_error() {
    let directory = tempfile::tempdir().unwrap();
    let clock = ClockWatch::default();
    let opened = Engine::open(directory.path(), clock.clone(), None)
        .await
        .unwrap();
    // The first read verifies the key. The second is after the claim sampled drain
    // and read due runs, in the poll that enters its wait.
    let waiting = clock.after(2);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = serve(
        opened.engine,
        listener,
        Router::new(),
        Mounts::default(),
        WATCHDOG,
    )
    .unwrap();

    timeout(WATCHDOG, async {
        let client = Client::new(&format!("http://{address}")).unwrap();
        let key = Call::with_key(opened.minted.unwrap());
        let request = ClaimRunRequest {
            functions: vec!["charge@v1".into()],
            lease_seconds: None,
            wait_seconds: Some(20),
        };
        let claim = tokio::spawn(async move { client.claim_run(&key, request).await });
        waiting.await.unwrap();
        server.drain();
        let error = claim.await.unwrap().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert_eq!(error.message, "the engine is stopping");
        assert_eq!(
            error.hint.as_deref(),
            Some("claim again once the engine is back")
        );
        server.close().await.unwrap();
    })
    .await
    .expect("drain woke the in-flight claim and returned its reply");
}
