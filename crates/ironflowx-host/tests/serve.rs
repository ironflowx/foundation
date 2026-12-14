use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use axum::{Router, routing::get};
use hyper_util::rt::{TokioExecutor, TokioIo};
use ironflowx_core::ErrorKind;
use ironflowx_host::{Mounts, serve};
use ironflowx_operations::{Engine, EngineError, HostClock};
use ironflowx_proto::{Call, ClaimRunRequest, Client, Operations};
use tokio::sync::oneshot;
use tokio::time::timeout;

mod common;
use common::ClockWatch;

const WATCHDOG: Duration = Duration::from_secs(5);

fn held_route() -> (Router, oneshot::Receiver<()>, oneshot::Receiver<()>) {
    let (entered, waiting) = oneshot::channel();
    let (held, dropped) = oneshot::channel::<()>();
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
    (router, waiting, dropped)
}

#[tokio::test]
async fn deadline_cancels_an_http2_handler_before_close_returns() {
    let directory = tempfile::tempdir().unwrap();
    let opened = Engine::open(directory.path(), HostClock, None)
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (router, waiting, mut dropped) = held_route();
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
    // The timer driver reads it twice as it starts, for the next deadline and to compare it,
    // then sleeps 5 s.
    let driver_read = clock.after(2);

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
        driver_read.await.unwrap();
        // The first read verifies the key. The second is after the claim sampled drain
        // and read due runs, in the poll that enters its wait.
        let waiting = clock.after(2);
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
        // Through the door and the client, as the engine gave it (#416).
        assert_eq!(error.reason.as_deref(), Some("engine_stopping"));
        assert_eq!(
            error.hint.as_deref(),
            Some("claim again once the engine is back")
        );
        server.close().await.unwrap();
    })
    .await
    .expect("drain woke the in-flight claim and returned its reply");
}

#[tokio::test]
async fn dropping_handle_cancels_http1_and_closes_engine() {
    let directory = tempfile::tempdir().unwrap();
    let opened = Engine::open(directory.path(), HostClock, None)
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (router, waiting, mut dropped) = held_route();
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
        let (mut http, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        let request = Request::get("/hold").body(Body::empty()).unwrap();
        let call = tokio::spawn(async move { http.send_request(request).await });
        waiting.await.unwrap();

        drop(server);
        assert!(call.await.unwrap().is_err());
        let reopened = loop {
            match Engine::open(directory.path(), HostClock, None).await {
                Err(EngineError::Locked) => tokio::task::yield_now().await,
                result => break result.unwrap(),
            }
        };
        assert_eq!(
            dropped.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
        reopened.engine.close().await;
    })
    .await
    .expect("dropping the handle stopped HTTP/1 and released the engine");
}
