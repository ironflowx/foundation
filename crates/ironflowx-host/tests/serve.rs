use std::io::{self, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Router, routing::get};
use hyper_util::rt::{TokioExecutor, TokioIo};
use ironflowx_core::{Clock, ErrorKind, Secret, Timestamp};
use ironflowx_host::{Mounts, serve};
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{Call, ClaimRunRequest, Client, Operations, WhoamiRequest};
use tokio::sync::oneshot;
use tokio::time::timeout;

const WATCHDOG: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn serves_composed_routes_and_logs_admitted_calls() {
    let log = Log::default();
    let output = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || output.clone())
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);

    let directory = tempfile::tempdir().unwrap();
    let opened = Engine::open(directory.path(), HostClock, None)
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route("/health", get(|| async { StatusCode::NO_CONTENT }))
        .fallback(|| async { StatusCode::IM_A_TEAPOT });
    let server = serve(
        opened.engine,
        listener,
        router,
        Mounts {
            rpc: "/api",
            probes: "/engine",
        },
        WATCHDOG,
    )
    .unwrap();

    timeout(WATCHDOG, async {
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut http, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(connection);
        for (path, status) in [
            ("/health", StatusCode::NO_CONTENT),
            ("/engine/health", StatusCode::OK),
            ("/engine/ready", StatusCode::OK),
            ("/ready", StatusCode::IM_A_TEAPOT),
        ] {
            let request = Request::get(format!("http://{address}{path}"))
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                http.send_request(request).await.unwrap().status(),
                status,
                "{path}"
            );
        }

        let client = Client::new(&format!("http://{address}/api")).unwrap();
        client
            .whoami(&Call::with_key(opened.minted.unwrap()), WhoamiRequest {})
            .await
            .unwrap();
        let fake_key = "secret-that-must-stay-out-of-the-access-log";
        let error = client
            .whoami(
                &Call::with_key(Secret::new(fake_key.to_owned())),
                WhoamiRequest {},
            )
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unauthenticated);

        server.close().await.unwrap();
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        let calls: Vec<_> = log
            .lines()
            .filter(|line| line.contains("IdentityService/Whoami"))
            .collect();
        assert_eq!(calls.len(), 2, "{log}");
        assert!(calls[0].contains("outcome=\"ok\""), "{log}");
        assert!(calls[1].contains("outcome=\"unauthenticated\""), "{log}");
        assert!(
            calls.iter().all(|line| line.contains("duration_ms=")),
            "{log}"
        );
        assert!(!log.contains(fake_key), "{log}");
        assert!(!log.contains(&error.message), "{log}");

        Engine::open(directory.path(), HostClock, None)
            .await
            .unwrap()
            .engine
            .close()
            .await;
    })
    .await
    .expect("serve, RPC and close finished");
}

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

/// Signals the test when the admitted claim reaches the engine's clock.
#[derive(Clone, Default)]
struct ClockWatch(Arc<Mutex<Option<oneshot::Sender<()>>>>);

impl Clock for ClockWatch {
    fn now(&self) -> Timestamp {
        if let Some(entered) = self.0.lock().unwrap().take() {
            let _ = entered.send(());
        }
        HostClock.now()
    }
}

#[tokio::test]
async fn drain_lets_an_in_flight_claim_return_the_stopping_error() {
    let directory = tempfile::tempdir().unwrap();
    let clock = ClockWatch::default();
    let opened = Engine::open(directory.path(), clock.clone(), None)
        .await
        .unwrap();
    let (entered, waiting) = oneshot::channel();
    *clock.0.lock().unwrap() = Some(entered);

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
