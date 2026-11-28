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
