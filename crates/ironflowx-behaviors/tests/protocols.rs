//! RUN-3 on every protocol: an engine served through its door, called over Connect JSON, Connect
//! binary, gRPC and gRPC-Web, answers a recorded step output byte for byte to every later call.
//! The RUN-13 tests compare replies after a proxy loses a lease reply. A repeated heartbeat
//! renews the lease again.

#[path = "../../ironflowx-operations/tests/json_docs/mod.rs"]
mod json_docs;
#[path = "support/log.rs"]
mod ledger_log;

use std::sync::Arc;

use connectrpc::Protocol;
use connectrpc::client::{CallOptions, ClientConfig, HttpClient};
use ironflowx_cell::ManualClock;
use ironflowx_core::Timestamp;
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_operations::Engine;
use ironflowx_proto::wire::{self, ExecutionServiceClient};
use ironflowx_proto::{
    BeginStepResponse, Call, Claim, CompleteStepResponse, GetRunRequest, Operation, Operations,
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
                    ..GetRunRequest::default()
                };
                engine.get_run(&admin, req).await.unwrap();
            };
            folded().await;
            let lease = claim().await;
            assert_eq!(
                begin(&lease, None).await,
                BeginStepResponse::Run {
                    attempt: 1,
                    timeout_at: None
                }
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

/// The proxy loses the first successful reply to each lease call. The client can replay the
/// same request, receiving the original answer from the recorded state (RUN-13). A heartbeat
/// can write again and its second renewal uses the time of that second call.
async fn repeat_lost_reply(operation: Operation) {
    use std::sync::Mutex;

    use ledger_log::log;

    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::middleware::{Next, from_fn};
    use axum::response::IntoResponse;
    use ironflowx_core::{ErrorKind, limits::MAX_MESSAGE_BYTES};
    use ironflowx_proto::{
        BeginStepRequest, ClaimRunRequest, Client, CompleteRunRequest, CompleteStepRequest,
        FailRunRequest, FailRunResponse, FailStepRequest, FailStepResponse, HeartbeatRequest,
        HeartbeatResponse, OpError, ReleaseRunRequest, RunEnd, RunStatus,
    };

    const AT: i64 = 1_800_000_000_000;
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(AT));
    let opened = Engine::open(dir.path(), clock.clone(), None).await.unwrap();
    let admin = Call::with_key(opened.minted.unwrap());
    let engine = Arc::new(opened.engine);
    let slot = Arc::new(Slot::starting());
    slot.open(engine.clone(), Open);
    let replies = Arc::new(Mutex::new(Vec::new()));
    let captured = replies.clone();
    let path = format!("/{}", operation.rpc());
    let app = router(slot.clone()).layer(from_fn(move |req: Request, next: Next| {
        let captured = captured.clone();
        let tracked = req.uri().path() == path;
        async move {
            let response = next.run(req).await;
            if !tracked || response.status() != StatusCode::OK {
                return response;
            }
            let (parts, body) = response.into_parts();
            let body = to_bytes(body, MAX_MESSAGE_BYTES).await.unwrap();
            let mut captured = captured.lock().unwrap();
            captured.push(body.clone());
            if captured.len() == 1 {
                StatusCode::BAD_GATEWAY.into_response()
            } else {
                (parts, Body::from(body)).into_response()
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
        ..Default::default()
    };
    let run_id = engine.start_run(&admin, start).await.unwrap().run_id;
    let get = GetRunRequest {
        run_id: run_id.to_string(),
        ..GetRunRequest::default()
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
    let begin = BeginStepRequest {
        lease: lease.clone(),
        position: 1,
        name: "pay".into(),
        ..Default::default()
    };
    if matches!(operation, Operation::CompleteStep | Operation::FailStep) {
        assert_eq!(
            engine.begin_step(&admin, begin.clone()).await.unwrap(),
            BeginStepResponse::Run {
                attempt: 1,
                timeout_at: None
            }
        );
    }
    let assert_lost = |err: OpError| {
        assert_eq!(
            (err.kind, err.hint.as_deref()),
            (
                ErrorKind::Unknown,
                Some("send the same call again, with the same lease: it repeats no work")
            ),
            "{operation:?}"
        );
        assert_eq!(replies.lock().unwrap().len(), 1, "{operation:?}");
    };
    let before_heartbeat = if operation == Operation::Heartbeat {
        engine.get_run(&admin, get.clone()).await.unwrap();
        clock.step(1_000);
        Some(log(dir.path()))
    } else {
        None
    };
    let before;
    macro_rules! replay {
        ($method:ident, $request:expr, $expected:expr) => {{
            let request = $request;
            assert_lost(client.$method(&admin, request.clone()).await.unwrap_err());
            let folded = engine.get_run(&admin, get.clone()).await.unwrap();
            before = (folded, log(dir.path()));
            if operation == Operation::Heartbeat {
                clock.step(1_000);
            }
            assert_eq!(
                client.$method(&admin, request).await.unwrap(),
                $expected,
                "{operation:?} replay"
            );
        }};
    }
    let due_at = Timestamp::from_millis(AT + 2_000);
    match operation {
        Operation::BeginStep => {
            replay!(
                begin_step,
                begin,
                BeginStepResponse::Run {
                    attempt: 1,
                    timeout_at: None
                }
            )
        }
        Operation::CompleteStep => replay!(
            complete_step,
            CompleteStepRequest {
                lease,
                position: 1,
                output: Some(b"7".to_vec()),
            },
            CompleteStepResponse::Completed {
                output: b"7".to_vec()
            }
        ),
        Operation::CompleteRun => replay!(
            complete_run,
            CompleteRunRequest {
                lease,
                steps: 0,
                output: Some(b"7".to_vec())
            },
            RunEnd {
                run_id,
                status: RunStatus::Completed,
                error: None
            }
        ),
        Operation::FailStep => replay!(
            fail_step,
            FailStepRequest {
                lease,
                position: 1,
                message: "retry the payment".into(),
                retry_after_seconds: Some(2),
                ..Default::default()
            },
            FailStepResponse::Retry { due_at }
        ),
        Operation::FailRun => replay!(
            fail_run,
            FailRunRequest {
                lease,
                message: Some("retry the body".into()),
                retry_after_seconds: Some(2),
                ..Default::default()
            },
            FailRunResponse::Retry { due_at }
        ),
        Operation::ReleaseRun => replay!(
            release_run,
            ReleaseRunRequest { lease },
            Timestamp::from_millis(AT)
        ),
        Operation::Heartbeat => replay!(
            heartbeat,
            HeartbeatRequest {
                leases: vec![lease]
            },
            HeartbeatResponse {
                results: vec![Ok(Timestamp::from_millis(AT + 62_000))]
            }
        ),
        _ => unreachable!(),
    }
    let after = engine.get_run(&admin, get).await.unwrap();
    let (before, bytes) = before;
    if matches!(operation, Operation::FailStep | Operation::FailRun) {
        assert_eq!(
            (
                before.status,
                before.execution,
                before.due_at,
                before.body_failures
            ),
            (
                RunStatus::Queued,
                1,
                Some(due_at),
                u32::from(operation == Operation::FailRun)
            ),
            "{operation:?} state after the lost reply"
        );
    }
    {
        let replies = replies.lock().unwrap();
        assert_eq!(replies.len(), 2, "{operation:?}");
        if let Some(initial) = before_heartbeat {
            assert_eq!(
                before.lease_until,
                Some(Timestamp::from_millis(AT + 61_000))
            );
            assert_eq!(after.lease_until, Some(Timestamp::from_millis(AT + 62_000)));
            assert!(initial != bytes, "first heartbeat appended no record");
            assert!(
                bytes != log(dir.path()),
                "repeated heartbeat appended no record"
            );
        } else {
            assert_eq!(replies[0], replies[1], "{operation:?} reply changed");
            assert_eq!(before, after, "{operation:?} run changed");
            assert!(bytes == log(dir.path()), "{operation:?} replay appended");
        }
    }
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    slot.close();
    Arc::try_unwrap(engine).ok().unwrap().close().await;
}

macro_rules! lost_reply_test {
    ($name:ident, $operation:ident) => {
        #[tokio::test]
        async fn $name() {
            repeat_lost_reply(Operation::$operation).await;
        }
    };
}

lost_reply_test!(a_lost_begin_step_reply, BeginStep);
lost_reply_test!(a_lost_complete_step_reply, CompleteStep);
lost_reply_test!(a_lost_complete_run_reply, CompleteRun);
lost_reply_test!(a_lost_fail_step_reply, FailStep);
lost_reply_test!(a_lost_fail_run_reply, FailRun);
lost_reply_test!(a_lost_release_run_reply, ReleaseRun);
lost_reply_test!(a_lost_heartbeat_reply, Heartbeat);
