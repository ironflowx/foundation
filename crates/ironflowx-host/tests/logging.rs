use std::io::{self, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Router, routing::get};
use hyper_util::rt::{TokioExecutor, TokioIo};
use ironflowx_core::{ErrorKind, Secret};
use ironflowx_host::{Logged, Mounts, serve};
use ironflowx_operations::{Engine, HostClock};
use ironflowx_proto::{Call, ClaimRunRequest, Client, Operations, WhoamiRequest};
use tokio::time::timeout;

const WATCHDOG: Duration = Duration::from_secs(5);

mod common;
use common::ClockWatch;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn capture(&self) {
        let output = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || output.clone())
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();
    }
}

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn logs_http_operations_and_cancelled_calls() {
    let log = Log::default();
    log.capture();
    assert_http_logs(&log).await;
    log.0.lock().unwrap().clear();
    assert_cancelled_logs(&log).await;
}

async fn assert_http_logs(log: &Log) {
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

async fn assert_cancelled_logs(log: &Log) {
    let directory = tempfile::tempdir().unwrap();
    let clock = ClockWatch::default();
    let engine = Arc::new(
        Engine::open(directory.path(), clock.clone(), None)
            .await
            .unwrap()
            .engine,
    );
    let call = engine.embedder_call("logging-test").unwrap();
    let logged = Logged::new(engine.clone());

    drop(logged.whoami(&call, WhoamiRequest {}));

    // Embedder calls skip the clock for key verification, so the first read is the claim's.
    let waiting = clock.after(1);
    let mut claim = Box::pin(logged.claim_run(
        &call,
        ClaimRunRequest {
            functions: vec!["charge@v1".into()],
            lease_seconds: None,
            wait_seconds: Some(20),
        },
    ));
    tokio::select! {
        reached = timeout(WATCHDOG, waiting) => reached.unwrap().unwrap(),
        _ = &mut claim => panic!("claim finished before it could be cancelled"),
    }
    drop(claim);

    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let calls: Vec<_> = log
        .lines()
        .filter(|line| line.contains("outcome="))
        .collect();
    assert_eq!(calls.len(), 2, "{log}");
    assert!(calls[0].contains("IdentityService/Whoami"), "{log}");
    assert!(calls[1].contains("ExecutionService/ClaimRun"), "{log}");
    assert!(
        calls
            .iter()
            .all(|line| line.contains("outcome=\"cancelled\"")),
        "{log}"
    );
    drop(logged);
    Arc::into_inner(engine).unwrap().close().await;
}
