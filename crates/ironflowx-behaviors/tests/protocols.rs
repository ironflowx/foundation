//! RUN-3 on every protocol: an engine served through its door, called over Connect JSON, Connect
//! binary, gRPC and gRPC-Web, answers a recorded step output byte for byte to every later call.

#[path = "../../ironflowx-operations/tests/json_docs/mod.rs"]
mod json_docs;

use std::sync::Arc;

use connectrpc::Protocol;
use connectrpc::client::{CallOptions, ClientConfig, HttpClient};
use ironflowx_cell::ManualClock;
use ironflowx_core::Timestamp;
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_operations::Engine;
use ironflowx_proto::wire::{self, ExecutionServiceClient};
use ironflowx_proto::{
    BeginStepResponse, Call, Claim, CompleteStepResponse, GetRunRequest, Operations,
    PutFunctionRequest, StartRunRequest,
};
use tokio::net::TcpListener;

struct Open;

impl Readiness for Open {
    async fn ready(&self) -> Result<(), WaitingOn> {
        Ok(())
    }
}

fn client(protocol: &str, addr: std::net::SocketAddr) -> ExecutionServiceClient<HttpClient> {
    let config = ClientConfig::new(format!("http://{addr}").parse().unwrap());
    let (http, config) = match protocol {
        "Connect JSON" => (HttpClient::plaintext(), config.json()),
        "Connect binary" => (HttpClient::plaintext(), config),
        "gRPC" => (
            HttpClient::plaintext_http2_only(),
            config.with_protocol(Protocol::Grpc),
        ),
        "gRPC-Web" => (
            HttpClient::plaintext(),
            config.with_protocol(Protocol::GrpcWeb),
        ),
        _ => unreachable!(),
    };
    ExecutionServiceClient::new(http, config)
}

/// For each protocol, 25 generated documents, 100 in all, each its own run: completed with one
/// document, completed again with another, then begun by a later execution with another as its
/// input; both later answers are the first document, byte for byte.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_output_is_answered_byte_for_byte_on_every_protocol() {
    let dir = tempfile::tempdir().unwrap();
    // Held leases never lapse: the clock does not move.
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(dir.path(), clock, None).await.unwrap();
    let key = opened.minted.expect("a fresh engine mints a key");
    let key = key.expose().to_owned();
    let engine = Arc::new(opened.engine);
    let admin = Call::with_key(ironflowx_core::Secret::new(key.clone()));
    let put = PutFunctionRequest {
        name: "charge".into(),
        code: "v1".into(),
        ..PutFunctionRequest::default()
    };
    engine.put_function(&admin, put).await.unwrap();
    let slot = Arc::new(Slot::starting());
    slot.open(engine.clone(), Open);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(axum::serve(listener, router(slot.clone())).into_future());
    let bearer = || CallOptions::default().with_header("authorization", format!("Bearer {key}"));
    let mut docs = json_docs::Gen::new();
    for protocol in ["Connect JSON", "Connect binary", "gRPC", "gRPC-Web"] {
        let client = client(protocol, addr);
        let claim = async || {
            let req = wire::ClaimRunRequest {
                functions: vec!["charge@v1".into()],
                wait_seconds: Some(0),
                ..Default::default()
            };
            let answer = client.claim_run_with_options(req, bearer()).await.unwrap();
            let claim = Option::<Claim>::try_from(answer.into_owned()).unwrap();
            claim.expect("a due run").lease.to_string()
        };
        let complete = async |lease: &str, output: &str| {
            let req = wire::CompleteStepRequest {
                lease: lease.to_owned(),
                position: 1,
                output: Some(output.to_owned()),
                ..Default::default()
            };
            let answer = client.complete_step_with_options(req, bearer()).await;
            CompleteStepResponse::try_from(answer.unwrap().into_owned()).unwrap()
        };
        let begin = async |lease: &str, input: Option<String>| {
            let req = wire::BeginStepRequest {
                lease: lease.to_owned(),
                position: 1,
                name: "s".into(),
                input,
                ..Default::default()
            };
            let answer = client.begin_step_with_options(req, bearer()).await;
            BeginStepResponse::try_from(answer.unwrap().into_owned()).unwrap()
        };
        for _ in 0..25 {
            let (first, second) = (docs.document(), docs.document());
            assert_ne!(first, second);
            let req = StartRunRequest {
                function: "charge".into(),
                ..StartRunRequest::default()
            };
            let run = engine
                .start_run(&admin, req)
                .await
                .unwrap()
                .run_id
                .to_string();
            // A claim reads the store as it is, folds to come or not; a read of the run waits
            // for every acknowledged write's fold, so the claim then sees it.
            let folded = async || {
                let req = GetRunRequest {
                    run_id: run.clone(),
                };
                engine.get_run(&admin, req).await.unwrap();
            };
            folded().await;
            let lease = claim().await;
            assert_eq!(
                begin(&lease, None).await,
                BeginStepResponse::Run { attempt: 1 }
            );
            let recorded = CompleteStepResponse::Completed {
                output: first.clone().into_bytes(),
            };
            assert_eq!(complete(&lease, &first).await, recorded, "{protocol}");
            assert_eq!(complete(&lease, &second).await, recorded, "{protocol}");
            let req = wire::ReleaseRunRequest {
                lease: lease.clone(),
                ..Default::default()
            };
            client
                .release_run_with_options(req, bearer())
                .await
                .unwrap();
            folded().await;
            // The run released is the one queued run: the others stay held.
            let later = claim().await;
            let replayed = begin(&later, Some(second)).await;
            let output = first.into_bytes();
            assert_eq!(
                replayed,
                BeginStepResponse::Completed { output },
                "{protocol}"
            );
        }
    }
    server.abort();
    slot.close();
    let engine = Arc::try_unwrap(engine)
        .ok()
        .expect("only the test holds it");
    engine.close().await;
}

#[tokio::test]
async fn a_committed_failure_repeats_its_due_time_after_the_door_loses_the_reply() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::http::StatusCode;
    use axum::middleware::{Next, from_fn};
    use axum::{extract::Request, response::IntoResponse};
    use ironflowx_core::ErrorKind;
    use ironflowx_proto::{
        BeginStepRequest, ClaimRunRequest, Client, FailRunRequest, FailRunResponse,
        FailStepRequest, FailStepResponse, RunStatus,
    };

    const AT: i64 = 1_800_000_000_000;
    for step in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(Timestamp::from_millis(AT));
        let opened = Engine::open(dir.path(), clock, None).await.unwrap();
        let admin = Call::with_key(opened.minted.unwrap());
        let engine = Arc::new(opened.engine);
        let slot = Arc::new(Slot::starting());
        slot.open(engine.clone(), Open);
        let lose_reply = Arc::new(AtomicBool::new(true));
        let armed = lose_reply.clone();
        let app = router(slot.clone()).layer(from_fn(move |req: Request, next: Next| {
            let armed = armed.clone();
            async move {
                let is_report = matches!(
                    req.uri().path(),
                    "/ironflowx.v1.ExecutionService/FailStep"
                        | "/ironflowx.v1.ExecutionService/FailRun"
                );
                let response = next.run(req).await;
                if is_report && armed.swap(false, Ordering::SeqCst) {
                    assert_eq!(response.status(), StatusCode::OK);
                    // A proxy loses the real reply after the door has received it from the engine.
                    StatusCode::BAD_GATEWAY.into_response()
                } else {
                    response
                }
            }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Client::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let put = PutFunctionRequest {
            name: "charge".into(),
            code: "v1".into(),
            ..Default::default()
        };
        engine.put_function(&admin, put).await.unwrap();
        let start = StartRunRequest {
            function: "charge".into(),
            ..StartRunRequest::default()
        };
        let run_id = engine.start_run(&admin, start).await.unwrap().run_id;
        let get = GetRunRequest {
            run_id: run_id.to_string(),
        };
        engine.get_run(&admin, get.clone()).await.unwrap();
        let claim = ClaimRunRequest {
            functions: vec!["charge@v1".into()],
            wait_seconds: Some(0),
            ..Default::default()
        };
        let lease = engine
            .claim_run(&admin, claim)
            .await
            .unwrap()
            .unwrap()
            .lease
            .to_string();
        let due_at = Timestamp::from_millis(AT + 2_000);
        let assert_lost = |err: ironflowx_proto::OpError| {
            assert_eq!(
                (err.kind, err.hint.as_deref()),
                (
                    ErrorKind::Unknown,
                    Some("send the same call again, with the same lease: it repeats no work")
                )
            );
            assert!(!lose_reply.load(Ordering::SeqCst));
        };
        let check_retry = |run: &ironflowx_proto::Run| {
            assert_eq!(
                (run.status, run.execution, run.due_at, run.body_failures),
                (RunStatus::Queued, 1, Some(due_at), u32::from(!step))
            );
        };
        if step {
            let begin = BeginStepRequest {
                lease: lease.clone(),
                position: 1,
                name: "pay".into(),
                ..Default::default()
            };
            assert_eq!(
                engine.begin_step(&admin, begin).await.unwrap(),
                BeginStepResponse::Run { attempt: 1 }
            );
            let req = FailStepRequest {
                lease,
                position: 1,
                message: "retry the payment".into(),
                retry_after_seconds: Some(2),
                ..Default::default()
            };
            assert_lost(client.fail_step(&admin, req.clone()).await.unwrap_err());
            let before = engine.get_run(&admin, get.clone()).await.unwrap();
            check_retry(&before);
            assert_eq!(
                client.fail_step(&admin, req).await.unwrap(),
                FailStepResponse::Retry { due_at }
            );
            assert_eq!(engine.get_run(&admin, get).await.unwrap(), before);
        } else {
            let req = FailRunRequest {
                lease,
                message: Some("retry the body".into()),
                retry_after_seconds: Some(2),
                ..Default::default()
            };
            assert_lost(client.fail_run(&admin, req.clone()).await.unwrap_err());
            let before = engine.get_run(&admin, get.clone()).await.unwrap();
            check_retry(&before);
            assert_eq!(
                client.fail_run(&admin, req).await.unwrap(),
                FailRunResponse::Retry { due_at }
            );
            assert_eq!(engine.get_run(&admin, get).await.unwrap(), before);
        }
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        slot.close();
        Arc::try_unwrap(engine).ok().unwrap().close().await;
    }
}
