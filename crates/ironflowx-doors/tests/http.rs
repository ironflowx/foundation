//! The HTTP door in front of a recording `Operations`.

mod common;
#[path = "http/replies.rs"]
mod replies;

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::Message as _;
use common::{
    CREATED, DATA, KEY, METADATA, Ready, Recording, batch, created, emitted, environments, event,
    event_page, key_page, serve, serving, whoami,
};
use connectrpc::client::{
    BoxFuture, CallOptions, ClientBody, ClientConfig, ClientTransport, HttpClient, full_body,
};
use connectrpc::{ErrorCode, Protocol};
use ironflowx_core::{ErrorKind, Scope, Timestamp};
use ironflowx_doors::{Slot, WaitingOn, router, rpc_routes};
use ironflowx_proto::wire::{
    self, EnvironmentServiceClient, EventServiceClient, ExecutionServiceClient,
    FunctionServiceClient, IdentityServiceClient, KeyServiceClient, RunServiceClient,
    WhoamiRequest, WhoamiResponse,
};
use ironflowx_proto::{
    Call, Client, CreatedKey, EmitBatchResponse, EmitRequest, EmitResponse, Environment, Event,
    EventPage, KeyPage, OpError, Operation, Operations, Whoami,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

const JSON: (&str, &[u8]) = ("content-type", b"application/json");

fn bearer() -> CallOptions {
    CallOptions::default().with_header("authorization", format!("Bearer {KEY}"))
}

const PROTOCOLS: [&str; 4] = ["Connect JSON", "Connect binary", "gRPC", "gRPC-Web"];

/// What a client of `protocol` is made of.
fn transport(protocol: &str, addr: SocketAddr) -> (HttpClient, ClientConfig) {
    let config = ClientConfig::new(format!("http://{addr}").parse().unwrap());
    match protocol {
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
    }
}

fn client_of(protocol: &str, addr: SocketAddr) -> IdentityServiceClient<HttpClient> {
    let (http, config) = transport(protocol, addr);
    IdentityServiceClient::new(http, config)
}

fn keys_of(protocol: &str, addr: SocketAddr) -> KeyServiceClient<HttpClient> {
    let (http, config) = transport(protocol, addr);
    KeyServiceClient::new(http, config)
}

fn events_of(protocol: &str, addr: SocketAddr) -> EventServiceClient<HttpClient> {
    let (http, config) = transport(protocol, addr);
    EventServiceClient::new(http, config)
}

fn functions_of(protocol: &str, addr: SocketAddr) -> FunctionServiceClient<HttpClient> {
    let (http, config) = transport(protocol, addr);
    FunctionServiceClient::new(http, config)
}

fn runs_of(protocol: &str, addr: SocketAddr) -> RunServiceClient<HttpClient> {
    let (http, config) = transport(protocol, addr);
    RunServiceClient::new(http, config)
}

/// Sends one HTTP/1.0 request, whose answer is not chunked, and reads the answer to its end: its
/// head and its body.
async fn send(
    addr: SocketAddr,
    line: &str,
    headers: &[(&str, &[u8])],
    body: &[u8],
) -> (String, String) {
    let mut head = format!("{line} HTTP/1.0\r\n").into_bytes();
    for (name, value) in headers {
        head.extend([name.as_bytes(), b": ", value, b"\r\n"].concat());
    }
    head.extend(format!("content-length: {}\r\n\r\n", body.len()).into_bytes());
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(&head).await.unwrap();
    // The door may refuse a body before all of it is written.
    let _ = stream.write_all(body).await;
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    let answer = String::from_utf8(answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").expect("an answer");
    (head.to_owned(), body.to_owned())
}

const WHOAMI: &str = "POST /ironflowx.v1.IdentityService/Whoami";
const GET_EVENT_JSON: &[u8] = br#"{"event_id":""}"#;

async fn serve_app(app: axum::Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

#[tokio::test]
async fn a_host_keeps_its_health_route_and_fallback() {
    let slot = Arc::new(Slot::starting());
    slot.open(
        Recording::answering(Ok(whoami())),
        Ready(Arc::new(Mutex::new(Ok(())))),
    );
    let app = axum::Router::new()
        .route("/health", axum::routing::get(|| async { "host health" }))
        .fallback(|| async { (http::StatusCode::NOT_FOUND, "host fallback") })
        .merge(rpc_routes(slot));
    let addr = serve_app(app).await;

    let (_, body) = send(addr, "GET /health", &[], b"").await;
    assert_eq!(body, "host health");
    for (line, headers, request) in [
        ("GET /ready", [].as_slice(), b"".as_slice()),
        ("POST /ironflowx.v1.IdentityService/Missing", &[JSON], b"{}"),
    ] {
        let (head, body) = send(addr, line, headers, request).await;
        assert!(head.starts_with("HTTP/1.0 404 "), "{line}: {head}");
        assert_eq!(body, "host fallback", "{line}");
    }
    let answer = client_of("Connect binary", addr)
        .whoami(WhoamiRequest::default())
        .await
        .unwrap();
    assert_eq!(Whoami::try_from(answer.into_owned()), Ok(whoami()));
}

#[tokio::test]
async fn a_host_mounts_the_door_under_a_prefix() {
    let slot = Arc::new(Slot::starting());
    slot.open(
        Recording::answering(Ok(whoami())),
        Ready(Arc::new(Mutex::new(Ok(())))),
    );
    let engine = axum::Router::new()
        .fallback(|| async { (http::StatusCode::NOT_FOUND, "engine host fallback") })
        .merge(router(slot));
    let app = axum::Router::new().nest("/engine", engine);
    let addr = serve_app(app).await;

    let client = Client::new(&format!("http://{addr}/engine")).unwrap();
    let answer = client
        .whoami(&Call::anonymous(), ironflowx_proto::WhoamiRequest {})
        .await;
    assert_eq!(answer, Ok(whoami()));
    for (line, expected) in [
        ("GET /engine/health", ""),
        ("GET /engine/ready", r#"{"ready":true}"#),
    ] {
        let (head, body) = send(addr, line, &[], b"").await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{line}: {head}");
        assert_eq!(body, expected, "{line}");
    }
    let (head, body) = send(addr, "GET /engine/missing", &[], b"").await;
    assert!(head.starts_with("HTTP/1.0 404 "), "{head}");
    assert_eq!(body, "engine host fallback");
}

/// SRV-2: what is served, at the name its operation has.
#[tokio::test]
async fn an_operation_is_served_at_its_rpc() {
    let (addr, operations) = serving(Ok(whoami())).await;
    // That operation's request, so its method.
    let requests = [
        format!("{NOTHING:?}"),
        "EmitBatchRequest { items: [] }".to_owned(),
        r#"EventId("")"#.to_owned(),
        "ListEventsRequest { limit: None, cursor: None, name: None }".to_owned(),
        "WhoamiRequest".to_owned(),
        "ListEnvironmentsRequest".to_owned(),
        "CreateKeyRequest { scopes: {}, expires_at: None, label: None, if_label_absent: false }".to_owned(),
        "ListKeysRequest { limit: None, cursor: None, label: None }".to_owned(),
        r#"RevokeKeyRequest { key_id: "" }"#.to_owned(),
        r#"PutFunctionRequest { name: "", code: "", triggers: [], max_attempts: None, first_delay_seconds: None, max_delay_seconds: None, run_timeout_seconds: None, step_timeout_seconds: None }"#.to_owned(),
        r#"GetFunctionRequest { name: "" }"#.to_owned(),
        "ListFunctionsRequest { limit: None, cursor: None }".to_owned(),
        r#"ForkRunRequest { run_id: "", from_step: 0, code: None, idempotency_key: None }"#.to_owned(),
        r#"StartRunRequest { function: "", input: None, idempotency_key: None }"#.to_owned(),
        r#"GetRunRequest { run_id: "", seen_journal_length: None, wait_seconds: None }"#.to_owned(),
        "ListRunsRequest { function: None, code: None, status: None, event_id: None, limit: None, cursor: None }"
            .to_owned(),
        r#"GetRunJournalRequest { run_id: "", position: None, limit: None, cursor: None }"#
            .to_owned(),
        r#"ExplainRunRequest { run_id: "" }"#.to_owned(),
        r#"RelabelRunRequest { run_id: "", code: "", if_unheld: false }"#.to_owned(),
        "ClaimRunRequest { functions: [], lease_seconds: None, wait_seconds: None }".to_owned(),
        r#"BeginStepRequest { lease: "", position: 0, name: "", once: false, input: None, sleep_seconds: None, sleep_until: None, timeout_seconds: None }"#
            .to_owned(),
        r#"CompleteStepRequest { lease: "", position: 0, output: None }"#.to_owned(),
        r#"FailStepRequest { lease: "", position: 0, code: None, message: "", final_failure: false, retry_after_seconds: None }"#.to_owned(),
        r#"CompleteRunRequest { lease: "", steps: 0, output: None }"#.to_owned(),
        r#"FailRunRequest { lease: "", failed_step: None, code: None, message: None, final_failure: None, retry_after_seconds: None }"#.to_owned(),
        "HeartbeatRequest { leases: [] }".to_owned(),
        r#"ReleaseRunRequest { lease: "" }"#.to_owned(),
    ];
    assert_eq!(requests.len(), Operation::ALL.len());
    for (op, request) in Operation::ALL.iter().zip(requests) {
        let line = format!("POST /{}", op.rpc());
        let body: &[u8] = if *op == Operation::GetEvent {
            GET_EVENT_JSON
        } else {
            b"{}"
        };
        let (head, _) = send(addr, &line, &[JSON], body).await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{line}: {head}");
        assert_eq!(operations.take_requests(), [request], "{line}");
    }
    let line = "POST /ironflowx.v1.EventService/GetEvents";
    let (head, _) = send(addr, line, &[JSON], b"{}").await;
    assert!(head.starts_with("HTTP/1.0 404 "), "{head}");
    assert_eq!(operations.take_requests(), [""; 0]);
}

/// A reply as received, compared with its expected protobuf, then as a domain value.
#[track_caller]
fn received<W, A>(answer: W, expected: W, protocol: &str, method: &str) -> A
where
    W: PartialEq + std::fmt::Debug,
    A: TryFrom<W>,
    A::Error: std::fmt::Debug,
{
    assert_eq!(answer, expected, "{protocol} {method} wire reply");
    A::try_from(answer).unwrap_or_else(|e| panic!("{protocol} {method}: {e:?}"))
}

/// SRV-1: one call in, unchanged, and its answer out, for each operation.
async fn call_and_answer(protocol: &str) {
    let (addr, operations) = serving(Ok(whoami())).await;
    let client = client_of(protocol, addr);
    let answer = client
        .whoami_with_options(WhoamiRequest::default(), bearer())
        .await
        .unwrap();
    let answer: Whoami = received(answer.into_owned(), replies::whoami(), protocol, "whoami");
    assert_eq!(answer, whoami(), "{protocol}");

    let (http, config) = transport(protocol, addr);
    let client = EnvironmentServiceClient::new(http, config);
    let answer = client
        .list_environments_with_options(wire::ListEnvironmentsRequest::default(), bearer())
        .await
        .unwrap();
    let answer: Vec<Environment> = received(
        answer.into_owned(),
        replies::environments(),
        protocol,
        "list_environments",
    );
    assert_eq!(answer, environments(), "{protocol}");

    let keys = keys_of(protocol, addr);
    let mut request = wire::CreateKeyRequest {
        scopes: vec!["admin".into(), "read".into(), "read".into()],
        label: Some("clé".into()),
        if_label_absent: true,
        ..Default::default()
    };
    let time = request.expires_at.get_or_insert_default();
    (time.seconds, time.nanos) = (1_800_000_000, 1_000_000);
    let answer = keys
        .create_key_with_options(request, bearer())
        .await
        .unwrap();
    let answer: CreatedKey = received(
        answer.into_owned(),
        replies::created(),
        protocol,
        "create_key",
    );
    assert_eq!(answer.key.expose(), CREATED, "{protocol}");
    assert_eq!(answer.info, created().info, "{protocol}");

    let request = wire::ListKeysRequest {
        limit: Some(u32::MAX),
        cursor: Some(String::new()),
        label: Some("clé".into()),
        ..Default::default()
    };
    let answer = keys
        .list_keys_with_options(request, bearer())
        .await
        .unwrap();
    let answer: KeyPage = received(answer.into_owned(), replies::keys(), protocol, "list_keys");
    assert_eq!(answer, key_page(), "{protocol}");

    let request = wire::RevokeKeyRequest {
        key_id: "no ID".into(),
        ..Default::default()
    };
    let answer = keys
        .revoke_key_with_options(request, bearer())
        .await
        .unwrap();
    // No fields, but an unknown one crosses the binary protocols; JSON drops it.
    let (): () = received(
        answer.into_owned(),
        wire::RevokeKeyResponse::default(),
        protocol,
        "revoke_key",
    );

    let events = events_of(protocol, addr);
    let item = wire::EmitRequest {
        name: "commande.passée".into(),
        data: Some(DATA.into()),
        metadata: Some(METADATA.into()),
        version: Some(i64::MIN),
        idempotency_key: Some("clé\0".into()),
        ..Default::default()
    };
    // Present and empty, which is not absent.
    let empty = wire::EmitRequest {
        data: Some(String::new()),
        metadata: Some(String::new()),
        version: Some(0),
        idempotency_key: Some(String::new()),
        ..Default::default()
    };
    let answer = events
        .emit_with_options(item.clone(), bearer())
        .await
        .unwrap();
    let answer: EmitResponse = received(
        answer.into_owned(),
        replies::emitted(false),
        protocol,
        "emit",
    );
    assert_eq!(answer, emitted(), "{protocol}");

    let request = wire::EmitBatchRequest {
        items: vec![item, empty, wire::EmitRequest::default()],
        ..Default::default()
    };
    let answer = events
        .emit_batch_with_options(request, bearer())
        .await
        .unwrap();
    // SRV-3: each kind of error, as an item.
    let answer: EmitBatchResponse = received(
        answer.into_owned(),
        replies::batch(),
        protocol,
        "emit_batch",
    );
    assert_eq!(answer, batch(), "{protocol}");

    let request = wire::GetEventRequest {
        event_id: Some("no ID".into()),
        ..Default::default()
    };
    let answer = events
        .get_event_with_options(request, bearer())
        .await
        .unwrap();
    let answer: Event = received(answer.into_owned(), replies::event(), protocol, "get_event");
    assert_eq!(answer, event(), "{protocol}");

    let request = wire::ListEventsRequest {
        limit: Some(u32::MAX),
        cursor: Some(String::new()),
        ..Default::default()
    };
    let answer = events
        .list_events_with_options(request, bearer())
        .await
        .unwrap();
    let answer: EventPage = received(
        answer.into_owned(),
        replies::events(),
        protocol,
        "list_events",
    );
    assert_eq!(answer, event_page(), "{protocol}");

    let item = EmitRequest {
        content_type: None,
        name: "commande.passée".into(),
        data: Some(DATA.into()),
        metadata: Some(METADATA.into()),
        version: Some(i64::MIN),
        idempotency_key: Some("clé\0".into()),
    };
    let empty = EmitRequest {
        content_type: None,
        name: String::new(),
        data: Some(vec![]),
        metadata: Some(vec![]),
        version: Some(0),
        idempotency_key: Some(String::new()),
    };
    let asked = [
        "WhoamiRequest".to_owned(),
        "ListEnvironmentsRequest".to_owned(),
        format!(
            "{:?}",
            ironflowx_proto::CreateKeyRequest {
                scopes: [Scope::Read, Scope::Admin].into(),
                expires_at: Some(Timestamp::from_millis(1_800_000_000_001)),
                label: Some("clé".into()),
                if_label_absent: true,
            }
        ),
        format!(
            "{:?}",
            ironflowx_proto::ListKeysRequest {
                limit: NonZeroU32::new(u32::MAX),
                cursor: Some(String::new()),
                label: Some("clé".into()),
            }
        ),
        format!(
            "{:?}",
            ironflowx_proto::RevokeKeyRequest {
                key_id: "no ID".into()
            }
        ),
        format!("{item:?}"),
        format!(
            "{:?}",
            ironflowx_proto::EmitBatchRequest {
                items: vec![item, empty, NOTHING],
            }
        ),
        format!(
            "{:?}",
            ironflowx_proto::GetEventRequest::EventId("no ID".into())
        ),
        format!(
            "{:?}",
            ironflowx_proto::ListEventsRequest {
                limit: NonZeroU32::new(u32::MAX),
                cursor: Some(String::new()),
                name: None,
            }
        ),
    ];
    assert_eq!(
        operations.take(),
        vec![Some(KEY.to_owned()); asked.len()],
        "{protocol}"
    );
    assert_eq!(operations.take_requests(), asked, "{protocol}");
    record_run_operations(protocol, addr, &operations).await;
}

macro_rules! protocol_recording_test {
    ($name:ident, $protocol:expr) => {
        #[tokio::test(flavor = "multi_thread")]
        async fn $name() {
            call_and_answer($protocol).await;
        }
    };
}

protocol_recording_test!(a_call_and_its_answer_cross_connect_json, "Connect JSON");
protocol_recording_test!(a_call_and_its_answer_cross_connect_binary, "Connect binary");
protocol_recording_test!(a_call_and_its_answer_cross_grpc, "gRPC");
protocol_recording_test!(a_call_and_its_answer_cross_grpc_web, "gRPC-Web");

/// The 0.4 rows, driven by the operation list. Requests get checked against the domain values
/// before their wire conversion. Replies are compared as received, then as domain values.
async fn record_run_operations(protocol: &str, addr: SocketAddr, recording: &Recording) {
    use ironflowx_proto as api;

    let functions = functions_of(protocol, addr);
    let runs = runs_of(protocol, addr);
    let (http, config) = transport(protocol, addr);
    let execution = ExecutionServiceClient::new(http, config);

    fn check_answer<W, A>(wire: W, expected: A, protocol: &str, method: &str)
    where
        A: TryFrom<W> + PartialEq + std::fmt::Debug,
        A::Error: std::fmt::Debug,
    {
        let actual =
            A::try_from(wire).unwrap_or_else(|error| panic!("{protocol} {method}: {error:?}"));
        assert_eq!(actual, expected, "{protocol} {method} reply");
    }

    macro_rules! crossed {
        ($service:ident, $method:ident, $request:expr, $wire:expr, $wire_answer:expr, $answer:expr) => {{
            let request = $request;
            let sent = format!("{request:?}");
            let answer = $service
                .$method($wire, bearer())
                .await
                .unwrap()
                .into_owned();
            assert_eq!(
                answer,
                $wire_answer,
                "{protocol} {} wire reply",
                stringify!($method)
            );
            check_answer(answer, $answer, protocol, stringify!($method));
            assert_eq!(
                recording.take(),
                [Some(KEY.to_owned())],
                "{protocol} {} key or call count",
                stringify!($method)
            );
            assert_eq!(
                recording.take_requests(),
                [sent],
                "{protocol} {} request",
                stringify!($method)
            );
        }};
    }

    for op in Operation::ALL {
        match op {
            Operation::Whoami
            | Operation::ListEnvironments
            | Operation::CreateKey
            | Operation::ListKeys
            | Operation::RevokeKey
            | Operation::Emit
            | Operation::EmitBatch
            | Operation::GetEvent
            | Operation::ListEvents => {}
            Operation::PutFunction => crossed!(
                functions,
                put_function_with_options,
                api::PutFunctionRequest {
                    name: "charge".into(),
                    code: "v3".into(),
                    triggers: vec!["order.placed".into()],
                    max_attempts: Some(6),
                    first_delay_seconds: Some(2),
                    max_delay_seconds: Some(90),
                    run_timeout_seconds: Some(60),
                    step_timeout_seconds: Some(30),
                },
                wire::PutFunctionRequest {
                    name: "charge".into(),
                    code: "v3".into(),
                    triggers: vec!["order.placed".into()],
                    max_attempts: Some(6),
                    first_delay_seconds: Some(2),
                    max_delay_seconds: Some(90),
                    run_timeout_seconds: Some(60),
                    step_timeout_seconds: Some(30),
                    ..Default::default()
                },
                replies::put(),
                common::put()
            ),
            Operation::GetFunction => crossed!(
                functions,
                get_function_with_options,
                api::GetFunctionRequest {
                    name: "charge".into()
                },
                wire::GetFunctionRequest {
                    name: "charge".into(),
                    ..Default::default()
                },
                replies::function(),
                common::function()
            ),
            Operation::ListFunctions => crossed!(
                functions,
                list_functions_with_options,
                api::ListFunctionsRequest {
                    limit: NonZeroU32::new(3),
                    cursor: Some("f.next".into())
                },
                wire::ListFunctionsRequest {
                    limit: Some(3),
                    cursor: Some("f.next".into()),
                    ..Default::default()
                },
                replies::functions(),
                common::function_page()
            ),
            Operation::ForkRun => crossed!(
                runs,
                fork_run_with_options,
                api::ForkRunRequest {
                    run_id: "source".into(),
                    from_step: 2,
                    code: Some("v2".into()),
                    idempotency_key: Some("fork:clé".into()),
                },
                wire::ForkRunRequest {
                    run_id: "source".into(),
                    from_step: 2,
                    code: Some("v2".into()),
                    idempotency_key: Some("fork:clé".into()),
                    ..Default::default()
                },
                wire::ForkRunResponse {
                    run_id: common::started().run_id.to_string(),
                    duplicate: common::started().duplicate,
                    ..Default::default()
                },
                common::started()
            ),
            Operation::StartRun => crossed!(
                runs,
                start_run_with_options,
                api::StartRunRequest {
                    function: "charge".into(),
                    input: Some(DATA.into()),
                    idempotency_key: Some("start:clé".into()),
                },
                wire::StartRunRequest {
                    function: "charge".into(),
                    input: Some(DATA.into()),
                    idempotency_key: Some("start:clé".into()),
                    ..Default::default()
                },
                replies::started(),
                common::started()
            ),
            Operation::GetRun => {
                crossed!(
                    runs,
                    get_run_with_options,
                    api::GetRunRequest {
                        run_id: common::run().run_id.to_string(),
                        seen_journal_length: Some(u32::MAX),
                        wait_seconds: Some(20),
                    },
                    wire::GetRunRequest {
                        run_id: common::run().run_id.to_string(),
                        seen_journal_length: Some(u32::MAX),
                        wait_seconds: Some(20),
                        ..Default::default()
                    },
                    replies::run(false),
                    common::run()
                );
                crossed!(
                    runs,
                    get_run_with_options,
                    api::GetRunRequest {
                        run_id: common::TRIGGERED.into(),
                        ..api::GetRunRequest::default()
                    },
                    wire::GetRunRequest {
                        run_id: common::TRIGGERED.into(),
                        ..Default::default()
                    },
                    replies::run(true),
                    common::triggered_run()
                );
            }
            Operation::ListRuns => crossed!(
                runs,
                list_runs_with_options,
                api::ListRunsRequest {
                    function: Some("charge".into()),
                    code: Some("v3".into()),
                    status: Some(api::RunStatus::Failed),
                    event_id: Some(common::event().event_id.to_string()),
                    limit: NonZeroU32::new(7),
                    cursor: Some("0123456789abcdef0123456789abcdef.12".into()),
                },
                wire::ListRunsRequest {
                    function: Some("charge".into()),
                    code: Some("v3".into()),
                    status: Some("failed".into()),
                    event_id: Some(common::event().event_id.to_string()),
                    limit: Some(7),
                    cursor: Some("0123456789abcdef0123456789abcdef.12".into()),
                    ..Default::default()
                },
                replies::runs(),
                common::run_page()
            ),
            Operation::GetRunJournal => crossed!(
                runs,
                get_run_journal_with_options,
                api::GetRunJournalRequest {
                    run_id: "no ID".into(),
                    position: Some(2),
                    limit: NonZeroU32::new(7),
                    cursor: Some(replies::JOURNAL_NEXT.into()),
                },
                wire::GetRunJournalRequest {
                    run_id: "no ID".into(),
                    position: Some(2),
                    limit: Some(7),
                    cursor: Some(replies::JOURNAL_NEXT.into()),
                    ..Default::default()
                },
                replies::journal(),
                common::journal()
            ),
            Operation::ExplainRun => crossed!(
                runs,
                explain_run_with_options,
                api::ExplainRunRequest {
                    run_id: common::TRIGGERED.into(),
                },
                wire::ExplainRunRequest {
                    run_id: common::TRIGGERED.into(),
                    ..Default::default()
                },
                replies::explained(),
                common::explained()
            ),
            Operation::RelabelRun => crossed!(
                runs,
                relabel_run_with_options,
                api::RelabelRunRequest {
                    run_id: common::TRIGGERED.into(),
                    code: "v2-hotfix".into(),
                    if_unheld: true,
                },
                wire::RelabelRunRequest {
                    run_id: common::TRIGGERED.into(),
                    code: "v2-hotfix".into(),
                    if_unheld: true,
                    ..Default::default()
                },
                replies::relabelled(),
                common::relabelled()
            ),
            Operation::ClaimRun => {
                for (pair, answer) in [
                    ("charge@v3", common::claim()),
                    (common::TRIGGERED, common::triggered_claim()),
                ] {
                    crossed!(
                        execution,
                        claim_run_with_options,
                        api::ClaimRunRequest {
                            functions: vec![pair.into()],
                            lease_seconds: Some(70),
                            wait_seconds: Some(8),
                        },
                        wire::ClaimRunRequest {
                            functions: vec![pair.into()],
                            lease_seconds: Some(70),
                            wait_seconds: Some(8),
                            ..Default::default()
                        },
                        replies::claim(pair == common::TRIGGERED),
                        answer
                    );
                }
            }
            Operation::BeginStep => crossed!(
                execution,
                begin_step_with_options,
                api::BeginStepRequest {
                    lease: "lease.7".into(),
                    position: 2,
                    name: "réserver".into(),
                    once: true,
                    input: Some(DATA.into()),
                    sleep_seconds: None,
                    sleep_until: None,
                    timeout_seconds: Some(5),
                },
                wire::BeginStepRequest {
                    lease: "lease.7".into(),
                    position: 2,
                    name: "réserver".into(),
                    once: true,
                    input: Some(DATA.into()),
                    timeout_seconds: Some(5),
                    ..Default::default()
                },
                replies::begun(),
                common::begun()
            ),
            Operation::CompleteStep => crossed!(
                execution,
                complete_step_with_options,
                api::CompleteStepRequest {
                    lease: "lease.7".into(),
                    position: 3,
                    output: Some(METADATA.into()),
                },
                wire::CompleteStepRequest {
                    lease: "lease.7".into(),
                    position: 3,
                    output: Some(METADATA.into()),
                    ..Default::default()
                },
                replies::step_output(),
                common::step_output()
            ),
            Operation::FailStep => crossed!(
                execution,
                fail_step_with_options,
                api::FailStepRequest {
                    lease: "lease.7".into(),
                    position: 2,
                    code: Some("no.credit".into()),
                    message: "payment refused".into(),
                    final_failure: true,
                    retry_after_seconds: Some(17),
                },
                wire::FailStepRequest {
                    lease: "lease.7".into(),
                    position: 2,
                    code: Some("no.credit".into()),
                    message: "payment refused".into(),
                    r#final: true,
                    retry_after_seconds: Some(17),
                    ..Default::default()
                },
                replies::step_failure(),
                api::FailStepResponse::Failed {
                    error: common::error()
                }
            ),
            Operation::CompleteRun => crossed!(
                execution,
                complete_run_with_options,
                api::CompleteRunRequest {
                    lease: "lease.7".into(),
                    steps: 3,
                    output: Some(DATA.into()),
                },
                wire::CompleteRunRequest {
                    lease: "lease.7".into(),
                    steps: 3,
                    output: Some(DATA.into()),
                    ..Default::default()
                },
                replies::run_end(),
                common::run_end()
            ),
            Operation::FailRun => {
                crossed!(
                    execution,
                    fail_run_with_options,
                    api::FailRunRequest {
                        lease: "lease.7".into(),
                        failed_step: None,
                        code: Some("no.credit".into()),
                        message: Some("payment refused".into()),
                        final_failure: Some(true),
                        retry_after_seconds: Some(17),
                    },
                    wire::FailRunRequest {
                        lease: "lease.7".into(),
                        failed_step: None,
                        code: Some("no.credit".into()),
                        message: Some("payment refused".into()),
                        r#final: Some(true),
                        retry_after_seconds: Some(17),
                        ..Default::default()
                    },
                    replies::run_failure(),
                    api::FailRunResponse::Retry {
                        due_at: common::released()
                    }
                );
                crossed!(
                    execution,
                    fail_run_with_options,
                    api::FailRunRequest {
                        lease: "lease.7".into(),
                        failed_step: Some(2),
                        ..Default::default()
                    },
                    wire::FailRunRequest {
                        lease: "lease.7".into(),
                        failed_step: Some(2),
                        ..Default::default()
                    },
                    replies::run_failure(),
                    api::FailRunResponse::Retry {
                        due_at: common::released()
                    }
                );
            }
            Operation::Heartbeat => crossed!(
                execution,
                heartbeat_with_options,
                api::HeartbeatRequest {
                    leases: vec!["first.7".into(), "second.8".into()]
                },
                wire::HeartbeatRequest {
                    leases: vec!["first.7".into(), "second.8".into()],
                    ..Default::default()
                },
                replies::renewed(),
                common::renewed()
            ),
            Operation::ReleaseRun => crossed!(
                execution,
                release_run_with_options,
                api::ReleaseRunRequest {
                    lease: "lease.7".into()
                },
                wire::ReleaseRunRequest {
                    lease: "lease.7".into(),
                    ..Default::default()
                },
                replies::released(),
                common::released()
            ),
        }
    }
}

/// An `EmitRequest` with nothing in it.
const NOTHING: EmitRequest = EmitRequest {
    content_type: None,
    name: String::new(),
    data: None,
    metadata: None,
    version: None,
    idempotency_key: None,
};

/// An absent field is `None`, and a request with none of them a whole one.
#[tokio::test]
async fn an_empty_request_asks_for_the_defaults() {
    let (addr, operations) = serving(Ok(whoami())).await;
    for (method, asked) in [
        (
            "KeyService/CreateKey",
            format!("{:?}", ironflowx_proto::CreateKeyRequest::default()),
        ),
        (
            "KeyService/ListKeys",
            format!("{:?}", ironflowx_proto::ListKeysRequest::default()),
        ),
        ("EventService/Emit", format!("{NOTHING:?}")),
        (
            "EventService/EmitBatch",
            format!("{:?}", ironflowx_proto::EmitBatchRequest { items: vec![] }),
        ),
        (
            "EventService/ListEvents",
            format!(
                "{:?}",
                ironflowx_proto::ListEventsRequest {
                    limit: None,
                    cursor: None,
                    name: None,
                }
            ),
        ),
    ] {
        let line = format!("POST /ironflowx.v1.{method}");
        let (head, _) = send(addr, &line, &[JSON], b"{}").await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
        assert_eq!(operations.take_requests(), [asked], "{method}");
    }
}

/// A request the wire cannot carry is `Invalid` before its key is read, whether or not the engine
/// is open (Proto).
#[tokio::test(flavor = "multi_thread")]
async fn a_request_the_wire_cannot_carry_is_invalid_before_its_key_is_read() {
    let (open, operations) = serving(Ok(whoami())).await;
    let starting = serve(Arc::new(Slot::starting())).await;
    let create = |scopes: &[&str], time: Option<(i64, i32)>| {
        let mut request = wire::CreateKeyRequest {
            scopes: scopes.iter().map(ToString::to_string).collect(),
            ..Default::default()
        };
        if let Some(time) = time {
            let sent = request.expires_at.get_or_insert_default();
            (sent.seconds, sent.nanos) = time;
        }
        request
    };
    for addr in [open, starting] {
        for protocol in PROTOCOLS {
            let keys = keys_of(protocol, addr);
            let mut requests = vec![
                create(&["own"], None),
                create(&["read", "Write"], None),
                create(&["execute", "exec"], None),
                create(&[""], None),
                create(&[], Some((1_800_000_000, 1))),
                create(&[], Some((1_800_000_000, 999_999))),
            ];
            // No JSON text says them.
            if protocol != "Connect JSON" {
                requests.extend([
                    create(&[], Some((-62_135_596_801, 999_000_000))),
                    create(&[], Some((253_402_300_800, 0))),
                    create(&[], Some((i64::MAX, 0))),
                    create(&[], Some((0, -1_000_000))),
                    create(&[], Some((0, 1_000_000_000))),
                ]);
            }
            for request in requests {
                let e = keys
                    .create_key_with_options(request.clone(), bearer())
                    .await
                    .err()
                    .unwrap();
                let shown = format!("{protocol}: {request:?}");
                let message = if request.scopes.is_empty() {
                    "a time is in whole milliseconds and in years 0001 to 9999"
                } else {
                    "a scope is read, write, admin or execute"
                };
                assert_eq!(wire::op_error(&e), Some(invalid(message)), "{shown}");
                assert_eq!(e.code, ErrorCode::InvalidArgument, "{shown}");
            }
            let request = wire::ListKeysRequest {
                limit: Some(0),
                ..Default::default()
            };
            let e = keys
                .list_keys_with_options(request, bearer())
                .await
                .err()
                .unwrap();
            let refused = invalid("a limit is at least 1");
            assert_eq!(wire::op_error(&e), Some(refused.clone()), "{protocol}");
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{protocol}");
            let request = wire::ListEventsRequest {
                limit: Some(0),
                ..Default::default()
            };
            let e = events_of(protocol, addr)
                .list_events_with_options(request, bearer())
                .await
                .err()
                .unwrap();
            assert_eq!(wire::op_error(&e), Some(refused.clone()), "{protocol}");
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{protocol}");
            let request = wire::ListFunctionsRequest {
                limit: Some(0),
                ..Default::default()
            };
            let e = functions_of(protocol, addr)
                .list_functions_with_options(request, bearer())
                .await
                .err()
                .unwrap();
            assert_eq!(wire::op_error(&e), Some(refused.clone()), "{protocol}");
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{protocol}");
            let request = wire::ListRunsRequest {
                limit: Some(0),
                ..Default::default()
            };
            let e = runs_of(protocol, addr)
                .list_runs_with_options(request, bearer())
                .await
                .err()
                .unwrap();
            assert_eq!(wire::op_error(&e), Some(refused), "{protocol}");
            assert_eq!(e.code, ErrorCode::InvalidArgument, "{protocol}");
            // A status is one of the four, as it prints.
            for status in ["", "Queued", "done", " queued"] {
                let request = wire::ListRunsRequest {
                    status: Some(status.into()),
                    ..Default::default()
                };
                let e = runs_of(protocol, addr)
                    .list_runs_with_options(request, bearer())
                    .await
                    .err()
                    .unwrap();
                let refused = invalid("a status is queued, running, completed or failed");
                assert_eq!(wire::op_error(&e), Some(refused), "{protocol} {status:?}");
            }
        }
        // A JSON text that is no time does not decode.
        for time in [
            "0000-12-31T23:59:59.999Z",
            "10000-01-01T00:00:00Z",
            "9999-12-31T23:59:59-00:01",
            "2027-01-15T08:00:00.0000000001Z",
        ] {
            let body = format!(r#"{{"expires_at":"{time}"}}"#);
            let line = "POST /ironflowx.v1.KeyService/CreateKey";
            let (head, body) = send(addr, line, &[JSON], body.as_bytes()).await;
            assert!(head.starts_with("HTTP/1.0 400 "), "{time}: {head}");
            assert!(body.contains(r#""code":"invalid_argument""#), "{body}");
        }
    }
    assert_eq!(operations.take(), []);
    // The library's reading of a time, as it is documented (Proto).
    let body = br#"{"expires_at":"2027-+1-15T08:00:00Z"}"#;
    let line = "POST /ironflowx.v1.KeyService/CreateKey";
    let (head, _) = send(open, line, &[JSON], body).await;
    assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
    let asked = ironflowx_proto::CreateKeyRequest {
        expires_at: Some(Timestamp::from_millis(1_800_000_000_000)),
        ..Default::default()
    };
    assert_eq!(operations.take_requests(), [format!("{asked:?}")]);
    // As is an array.
    let (head, _) = send(open, line, &[JSON], br#"[["admin"]]"#).await;
    assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
    let asked = ironflowx_proto::CreateKeyRequest {
        scopes: [Scope::Admin].into(),
        ..Default::default()
    };
    assert_eq!(operations.take_requests(), [format!("{asked:?}")]);
    let (head, _) = send(open, line, &[JSON], br#"[["own"]]"#).await;
    assert!(head.starts_with("HTTP/1.0 400 "), "{head}");
    // The neighbors of the times above are carried.
    for (time, millis) in [
        ((-62_135_596_800, 0), -62_135_596_800_000),
        ((253_402_300_799, 999_000_000), 253_402_300_799_999),
    ] {
        for protocol in PROTOCOLS {
            let keys = keys_of(protocol, open);
            keys.create_key(create(&[], Some(time))).await.unwrap();
            let asked = ironflowx_proto::CreateKeyRequest {
                expires_at: Some(Timestamp::from_millis(millis)),
                ..Default::default()
            };
            assert_eq!(operations.take_requests(), [format!("{asked:?}")]);
        }
    }
}

fn invalid(message: &str) -> OpError {
    OpError {
        reason: None,
        kind: ErrorKind::Invalid,
        message: message.into(),
        hint: None,
    }
}

/// Connect calls a read with GET, and nothing that changes state.
#[tokio::test]
async fn only_a_read_is_called_with_get() {
    let (addr, operations) = serving(Ok(whoami())).await;
    for op in Operation::ALL {
        let message = if *op == Operation::GetEvent {
            "%7B%22event_id%22%3A%22%22%7D"
        } else {
            "%7B%7D"
        };
        let line = format!(
            "GET /{}?connect=v1&encoding=json&message={message}",
            op.rpc()
        );
        let (head, _) = send(addr, &line, &[], b"").await;
        let status = if op.changes_state() { "405" } else { "200" };
        assert!(
            head.starts_with(&format!("HTTP/1.0 {status} ")),
            "{line}: {head}"
        );
        assert_eq!(
            operations.take().len(),
            usize::from(!op.changes_state()),
            "{line}"
        );
    }
}

const ANSWER: &str = r#"{"key_id":"0190b5f0-0000-7000-8000-000000000001","scopes":["read","admin"],"environment":"default/main","expires_at":"2027-01-15T08:00:00.123Z"}"#;

/// D78: the proto's own names, and the time in RFC 3339, whole milliseconds.
#[tokio::test]
async fn the_json_names_are_the_protos() {
    let (addr, _) = serving(Ok(whoami())).await;
    let (head, body) = send(addr, WHOAMI, &[JSON], b"{}").await;
    assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
    assert_eq!(body, ANSWER);
    let mut items = vec![
        r#"{"ok":{"event_id":"0190b5f0-0000-7000-8000-000000000005"}}"#.to_owned(),
        r#"{"ok":{"event_id":"0190b5f0-0000-7000-8000-000000000005","duplicate":true}}"#.to_owned(),
    ];
    for kind in replies::KINDS {
        for detail in [
            r#","reason":"future_code""#,
            r#","hint":"""#,
            r#","hint":"do\nthis""#,
        ] {
            items.push(format!(
                r#"{{"error":{{"kind":"{kind}","message":"réfusé % \"x\""{detail}}}}}"#
            ));
        }
    }
    let batch = format!(r#"{{"items":[{}]}}"#, items.join(","));
    let line = "POST /ironflowx.v1.EventService/EmitBatch";
    let (head, body) = send(addr, line, &[JSON], br#"{"items":[{}]}"#).await;
    assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
    assert_eq!(body, batch);
    for (method, answer) in [
        (
            "EnvironmentService/ListEnvironments",
            r#"{"environments":[{"env":"0190b5f0-0000-7000-8000-000000000003.00112233445566778899aabbccddeeff","name":"main","address":"default/main","project_id":"0190b5f0-0000-7000-8000-000000000004","created_at":"2023-11-14T22:13:20.009Z"}]}"#.to_owned(),
        ),
        (
            "KeyService/CreateKey",
            format!(r#"{{"key":"{CREATED}","info":{INFO}}}"#),
        ),
        (
            "KeyService/ListKeys",
            format!(
                r#"{{"keys":[{INFO},{{"key_id":"0190b5f0-0000-7000-8000-000000000001","scopes":["admin"],"origin":"minted","created_at":"1970-01-01T00:00:00Z","status":"revoked"}}],"next":"0123.7"}}"#
            ),
        ),
        ("KeyService/RevokeKey", "{}".to_owned()),
        (
            "EventService/Emit",
            r#"{"event_id":"0190b5f0-0000-7000-8000-000000000005"}"#.to_owned(),
        ),
        ("EventService/EmitBatch", "{}".to_owned()),
        ("EventService/GetEvent", EVENT.to_owned()),
        ("RunService/ListRuns", RUNS.to_owned()),
        (
            "EventService/ListEvents",
            format!(
                r#"{{"events":[{EVENT},{{"event_id":"0190b5f0-0000-7000-8000-000000000005","name":"commande.passée","data":"null","version":"1","time":"2023-11-14T22:13:20.120Z","emitted_by":"embedder:a b"}}],"next":"0123.7"}}"#
            ),
        ),
    ] {
        let line = format!("POST /ironflowx.v1.{method}");
        let request = if method == "EventService/GetEvent" {
            GET_EVENT_JSON
        } else {
            b"{}"
        };
        let (head, body) = send(addr, &line, &[JSON], request).await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
        assert_eq!(body, answer, "{method}");
    }
}

const EVENT: &str = concat!(
    r#"{"event_id":"0190b5f0-0000-7000-8000-000000000005","name":"commande.passée","#,
    r#""data":"\t{ \"b\": 1.50,\r\n \"a\": [9007199254740993, \"\\u00e9é\\\\\\\"\", 1e2] } ","#,
    "\"metadata\":\"{\\\"z\\\":\\\"\u{7f}\u{2028}😀\\\\ud83d\\\\ude00\\\\/\\\" , \\\"a\\\":-0}\",",
    r#""version":"9223372036854775807","idempotency_key":"clé\u0001","#,
    r#""time":"2023-11-14T22:13:20.120Z","#,
    r#""emitted_by":"key:0190b5f0-0000-7000-8000-000000000001"}"#,
);

/// A started run with each field at or near its edge and no two alike, a run an event created
/// whose error is a codeless body failure, `{}`, and one with no error, which has no `error`.
const RUNS: &str = concat!(
    r#"{"runs":[{"run_id":"0190b5f0-0000-7000-8000-000000000006","function":"charge","#,
    r#""code":"v1","status":"failed","created_at":"2023-11-14T22:13:20.003Z","#,
    r#""created_by":"key:0190b5f0-0000-7000-8000-000000000001","#,
    r#""due_at":"2023-11-14T22:13:20.004Z","execution":4294967295,"#,
    r#""lease_until":"2023-11-14T22:13:20.005Z","steps":1000,"step":"réserve\u0001","#,
    r#""lost_leases":4294967294,"error":{"code":"ironflowx.step_order","#,
    r#""step":{"position":4294967292,"name":"débite\u0002"}},"#,
    r#""ended_at":"2023-11-14T22:13:20.006Z","body_failures":4294967293},"#,
    r#"{"run_id":"0190b5f0-0000-7000-8000-000000000006","function":"charge","code":"v1","#,
    r#""status":"queued","event_id":"0190b5f0-0000-7000-8000-000000000005","#,
    r#""created_at":"2023-11-14T22:13:20.003Z","created_by":"embedder:app","#,
    r#""error":{},"body_failures":1},"#,
    r#"{"run_id":"0190b5f0-0000-7000-8000-000000000006","function":"charge","code":"v1","#,
    r#""status":"queued","event_id":"0190b5f0-0000-7000-8000-000000000005","#,
    r#""created_at":"2023-11-14T22:13:20.003Z","created_by":"embedder:app"}],"#,
    r#""next":"0123456789abcdef0123456789abcdef.7"}"#,
);

const INFO: &str = r#"{"key_id":"0190b5f0-0000-7000-8000-000000000002","label":"agent é","scopes":["read","write"],"origin":"created","created_by":"0190b5f0-0000-7000-8000-000000000001","created_at":"2023-11-14T22:13:20.001Z","expires_at":"2027-01-15T08:00:00.120Z","status":"active"}"#;

/// SRV-3: kind, message, hint and reason, on every protocol, under the kind's Connect code.
#[tokio::test(flavor = "multi_thread")]
async fn every_error_crosses_every_protocol() {
    let (addr, operations) = serving(Ok(whoami())).await;
    let clients = PROTOCOLS.map(|protocol| (protocol, client_of(protocol, addr)));
    for (kind, code) in [
        (ErrorKind::Invalid, ErrorCode::InvalidArgument),
        (ErrorKind::Unauthenticated, ErrorCode::Unauthenticated),
        (ErrorKind::PermissionDenied, ErrorCode::PermissionDenied),
        (ErrorKind::NotFound, ErrorCode::NotFound),
        (ErrorKind::Unknown, ErrorCode::Unknown),
        (ErrorKind::ResourceExhausted, ErrorCode::ResourceExhausted),
        (ErrorKind::Unavailable, ErrorCode::Unavailable),
        (ErrorKind::Internal, ErrorCode::Internal),
        (ErrorKind::Conflict, ErrorCode::FailedPrecondition),
    ] {
        for (message, hint, reason) in [
            (
                "missing scope: réad % \"x\"".to_owned(),
                None,
                Some("future_code"),
            ),
            ("m".repeat(4_096), None, None),
            (
                String::new(),
                Some("créez une clé\nwith scope read".to_owned()),
                Some("future_code"),
            ),
        ] {
            let sent = OpError {
                reason: reason.map(str::to_owned),
                kind,
                message,
                hint,
            };
            *operations.answer.lock().unwrap() = Err(sent.clone());
            for (protocol, client) in &clients {
                let e = client.whoami(WhoamiRequest::default()).await.err().unwrap();
                assert_eq!(e.code, code, "{protocol}");
                assert_eq!(e.message.as_ref(), Some(&sent.message), "{protocol}");
                assert_eq!(wire::op_error(&e), Some(sent.clone()), "{protocol}");
            }
        }
    }
}

type Headers = Vec<(&'static str, Vec<u8>)>;

/// The Wire table's "Key" row: what each request presents to the engine.
#[tokio::test]
async fn the_key_is_the_one_authorization_headers_and_nothing_elses() {
    let (addr, operations) = serving(Ok(whoami())).await;
    let key = KEY.as_bytes();
    let with = |before: &str| [before.as_bytes(), key].concat();
    let none: Option<&str> = None;
    let malformed = Some("malformed");
    let auth = "authorization";
    #[rustfmt::skip]
    let cases: Vec<(Headers, Option<&str>)> = vec![
        (vec![], none),
        (vec![(auth, with("Bearer "))], Some(KEY)),
        (vec![(auth, with("bearer "))], Some(KEY)),
        (vec![(auth, with("BEARER   "))], Some(KEY)),
        (vec![("AUTHORIZATION", with("Bearer "))], Some(KEY)),
        (vec![(auth, b"Bearer".to_vec())], none),
        (vec![(auth, b"Bearer ".to_vec())], none),
        (vec![(auth, b"Bearer x".to_vec())], Some("x")),
        // No Bearer key.
        (vec![(auth, vec![])], malformed),
        (vec![(auth, with(""))], malformed),
        (vec![(auth, with("Basic "))], malformed),
        (vec![(auth, with("Basic Bearer "))], malformed),
        (vec![(auth, with("Bearer\t"))], malformed),
        (vec![(auth, with("Bearer:"))], malformed),
        (vec![(auth, with("Bearer"))], malformed),
        (vec![(auth, [b"Bearer ".as_slice(), key, b"\xff"].concat())], malformed),
        (vec![(auth, [b"Bearer ".as_slice(), key, "é".as_bytes()].concat())], malformed),
        (vec![(auth, with("Bearer ")), (auth, with("Bearer "))], malformed),
        (vec![(auth, with("Bearer ")), (auth, b"Basic x".to_vec())], malformed),
        (vec![(auth, vec![]), (auth, with("Bearer "))], malformed),
        // Nothing else is read.
        (vec![("x-test-credential", with(""))], none),
        (vec![("proxy-authorization", with("Bearer "))], none),
        (vec![("trailer-authorization", with("Bearer "))], none),
        (vec![("cookie", with("authorization=Bearer "))], none),
    ];
    for (headers, presented) in cases {
        let mut sent = vec![JSON];
        sent.extend(
            headers
                .iter()
                .map(|(name, value)| (*name, value.as_slice())),
        );
        let (head, _) = send(addr, WHOAMI, &sent, b"{}").await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
        let shown = headers
            .iter()
            .map(|(name, value)| format!("{name}: {}", value.escape_ascii()))
            .collect::<Vec<_>>();
        let presented = presented.map(str::to_owned);
        assert_eq!(operations.take(), [presented], "{shown:?}");
    }
}

#[tokio::test]
async fn a_key_in_the_url_is_not_read() {
    let (addr, operations) = serving(Ok(whoami())).await;
    for line in [
        format!("{WHOAMI}?token={KEY}&authorization=Bearer%20{KEY}"),
        // A read, so Connect may call it with GET.
        format!(
            "GET /ironflowx.v1.IdentityService/Whoami?connect=v1&encoding=json&message=%7B%7D&token={KEY}"
        ),
    ] {
        let headers: &[_] = if line.starts_with("GET") {
            &[]
        } else {
            &[JSON]
        };
        let (head, _) = send(addr, &line, headers, b"{}").await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{line}: {head}");
        assert_eq!(operations.take(), [None], "{line}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slot_answers_for_its_engine_until_it_is_open() {
    let slot = Arc::new(Slot::starting());
    let addr = serve(slot.clone()).await;
    let starting = OpError {
        reason: None,
        kind: ErrorKind::Unavailable,
        message: "the engine is unavailable".into(),
        hint: Some("the engine is starting".into()),
    };
    for protocol in PROTOCOLS {
        let client = client_of(protocol, addr);
        let e = client.whoami(WhoamiRequest::default()).await.err().unwrap();
        assert_eq!(wire::op_error(&e), Some(starting.clone()), "{protocol}");
    }
    let state = Arc::new(Mutex::new(Ok(())));
    let ready = async |expected: &str, body: &str| {
        for (path, status, body) in [("/health", "200", ""), ("/ready", expected, body)] {
            let (head, answered) = send(addr, &format!("GET {path}"), &[], b"").await;
            assert!(
                head.starts_with(&format!("HTTP/1.0 {status} ")),
                "{path}: {head}"
            );
            assert_eq!(answered, body, "{path}");
        }
    };
    ready("503", r#"{"ready":false,"waiting_on":"open"}"#).await;
    slot.open(Recording::answering(Ok(whoami())), Ready(state.clone()));
    ready("200", r#"{"ready":true}"#).await;
    for (waiting_on, body) in [
        (
            WaitingOn::ControlPlane,
            r#"{"ready":false,"waiting_on":"control_plane"}"#,
        ),
        (
            WaitingOn::Ledger,
            r#"{"ready":false,"waiting_on":"ledger"}"#,
        ),
    ] {
        *state.lock().unwrap() = Err(waiting_on);
        ready("503", body).await;
    }
    *state.lock().unwrap() = Ok(());
    ready("200", r#"{"ready":true}"#).await;
    for protocol in PROTOCOLS {
        let client = client_of(protocol, addr);
        let answer = client.whoami(WhoamiRequest::default()).await.unwrap();
        let answer: WhoamiResponse = answer.into_owned();
        assert_eq!(Whoami::try_from(answer), Ok(whoami()), "{protocol}");
    }
}

/// D73: no page the event rules admit is as large as this one, which fits a message on each
/// protocol, and, but in JSON, the 4 MiB a client commonly takes. ironflowx/ironflow's `remote.rs`
/// lists the largest an engine answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_larger_than_any_fits() {
    let (addr, operations) = serving(Ok(whoami())).await;
    // Escaping doubles every byte, the most it does to a byte of JSON text.
    let text = |size: usize| vec![b'"'; size];
    let events: Vec<_> = (0..200)
        .map(|i| Event {
            name: "\"".repeat(256),
            data: text(if i == 0 { 15_662 } else { 15_534 }),
            metadata: Some(text(200)),
            // A control character is the longest escape.
            idempotency_key: Some("\u{1}".repeat(256)),
            // Longer, in JSON and in binary, than any the rules admit.
            version: i64::MAX,
            time: Timestamp::from_millis(-1),
            emitted_by: format!("embedder:{}", "\"".repeat(128)).parse().unwrap(),
            ..event()
        })
        .collect();
    // 3 MiB, and 6 bytes more an event than it may hold: more than the 2 by which its length
    // prefixes are shorter than the longest.
    let bytes: usize = events.iter().map(|e| e.data.len() + 200).sum();
    assert_eq!(bytes, 3 * 1024 * 1024 + 200 * 6);
    let page = EventPage {
        events,
        next: Some(format!("{}.{}", "f".repeat(32), u64::MAX)),
    };
    *operations.page.lock().unwrap() = Some(page.clone());
    let line = "POST /ironflowx.v1.EventService/ListEvents";
    let (_, json) = send(addr, line, &[JSON], b"{}").await;
    let proto = wire::ListEventsResponse::from(page.clone());
    let sizes = (json.len(), proto.encode_to_vec().len());
    assert_eq!(sizes, (6_794_331, 3_293_983));
    for protocol in PROTOCOLS {
        let request = wire::ListEventsRequest::default();
        let answer = events_of(protocol, addr).list_events(request.clone()).await;
        if protocol == "Connect JSON" {
            let e = answer.err().unwrap();
            assert_eq!(e.code, ErrorCode::ResourceExhausted);
        } else {
            let answer = EventPage::try_from(answer.unwrap().into_owned());
            assert!(answer == Ok(page.clone()), "{protocol}");
        }
        let (http, config) = transport(protocol, addr);
        let config = config.with_default_max_message_size(wire::MAX_MESSAGE);
        let client = EventServiceClient::new(http, config);
        let answer = client.list_events(request).await.unwrap().into_owned();
        assert!(
            EventPage::try_from(answer) == Ok(page.clone()),
            "{protocol}"
        );
    }
}

/// Sends every request with this body in place of its own.
#[derive(Clone)]
struct WithBody(HttpClient, Vec<u8>);

impl ClientTransport for WithBody {
    type ResponseBody = <HttpClient as ClientTransport>::ResponseBody;
    type Error = <HttpClient as ClientTransport>::Error;

    fn send(
        &self,
        request: http::Request<ClientBody>,
    ) -> BoxFuture<'static, Result<http::Response<Self::ResponseBody>, Self::Error>> {
        let body = full_body(self.1.clone().into());
        self.0.send(request.map(|_| body))
    }
}

/// Text that is not UTF-8 is no field of any message: it is refused before the key is read.
#[tokio::test(flavor = "multi_thread")]
async fn text_that_is_not_utf8_is_refused() {
    let (open, operations) = serving(Ok(whoami())).await;
    let starting = serve(Arc::new(Slot::starting())).await;
    // The client of `protocol` that sends `message`, with the bytes `text` in `field` of an emit.
    let sending = |protocol, addr, message: Vec<u8>| {
        let (http, config) = transport(protocol, addr);
        let body = match protocol {
            "Connect JSON" | "Connect binary" => message,
            _ => [&[0, 0, 0, 0, message.len() as u8][..], &message].concat(),
        };
        EventServiceClient::new(WithBody(http, body), config)
    };
    let fields = [
        (1, "name"),
        (2, "data"),
        (3, "metadata"),
        (5, "idempotency_key"),
    ];
    for addr in [open, starting] {
        for protocol in PROTOCOLS {
            for (number, name) in fields {
                let json = [format!("{{\"{name}\":\"").as_bytes(), b"\xff\xfe\"}"].concat();
                let proto = vec![number << 3 | 2, 2, 0xff, 0xfe];
                let (item, batch) = if protocol == "Connect JSON" {
                    let batch = [&b"{\"items\":["[..], &json, b"]}"].concat();
                    (json, batch)
                } else {
                    let batch = [&[0x0a, 4][..], &proto].concat();
                    (proto, batch)
                };
                // As the request of an emit, and as an item.
                let one = sending(protocol, addr, item);
                let one = one.emit_with_options(wire::EmitRequest::default(), bearer());
                let many = sending(protocol, addr, batch);
                let many =
                    many.emit_batch_with_options(wire::EmitBatchRequest::default(), bearer());
                for e in [one.await.err().unwrap(), many.await.err().unwrap()] {
                    assert_eq!(e.code, ErrorCode::InvalidArgument, "{protocol}: {name}");
                    assert_eq!(wire::op_error(&e), None, "{protocol}: {name}");
                }
            }
        }
    }
    assert_eq!(operations.take(), []);
    // The same bytes, but text.
    for protocol in &PROTOCOLS[1..] {
        let client = sending(protocol, open, vec![0x12, 2, 0xc3, 0xa9]);
        let request = wire::EmitRequest::default();
        client.emit_with_options(request, bearer()).await.unwrap();
        let asked = EmitRequest {
            data: Some("é".into()),
            ..NOTHING
        };
        assert_eq!(operations.take_requests(), [format!("{asked:?}")]);
    }
}

#[tokio::test]
async fn a_request_body_holds_at_most_16_mib() {
    let (addr, operations) = serving(Ok(whoami())).await;
    // A field the message does not have is ignored.
    let body = |size: usize| format!(r#"{{"x":"{}"}}"#, "a".repeat(size - 8)).into_bytes();
    let (head, _) = send(addr, WHOAMI, &[JSON], &body(16 * 1024 * 1024)).await;
    assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
    assert_eq!(operations.take(), [None]);
    let (head, refused) = send(addr, WHOAMI, &[JSON], &body(16 * 1024 * 1024 + 1)).await;
    assert!(head.starts_with("HTTP/1.0 429 "), "{head}");
    assert!(
        refused.contains(r#""code":"resource_exhausted""#),
        "{refused}"
    );
    assert_eq!(operations.take(), []);
}

#[tokio::test]
async fn nothing_is_compressed() {
    let (addr, operations) = serving(Ok(whoami())).await;
    for encoding in [b"gzip".as_slice(), b"zstd"] {
        let headers = [JSON, ("content-encoding", encoding)];
        let (head, _) = send(addr, WHOAMI, &headers, b"{}").await;
        assert!(head.starts_with("HTTP/1.0 501 "), "{head}");
        assert_eq!(operations.take(), []);
        let headers = [JSON, ("accept-encoding", encoding)];
        let (head, body) = send(addr, WHOAMI, &headers, b"{}").await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{head}");
        assert!(!head.contains("content-encoding"), "{head}");
        assert_eq!(body, ANSWER);
        assert_eq!(operations.take(), [None]);
    }
}

#[tokio::test]
async fn a_request_that_does_not_decode_is_refused_before_its_key_is_read() {
    let (addr, operations) = serving(Ok(whoami())).await;
    let (head, refused) = send(addr, WHOAMI, &[JSON], b"{").await;
    assert!(head.starts_with("HTTP/1.0 400 "), "{head}");
    assert!(
        refused.contains(r#""code":"invalid_argument""#),
        "{refused}"
    );
    assert_eq!(operations.take(), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_callers_deadline_is_honored_on_every_protocol() {
    let (addr, operations) = serving(Ok(whoami())).await;
    operations.hangs.store(true, Relaxed);
    let headers = [JSON, ("connect-timeout-ms", b"50")];
    let (head, refused) = send(addr, WHOAMI, &headers, b"{}").await;
    assert!(head.starts_with("HTTP/1.0 504 "), "{head}");
    assert!(
        refused.contains(r#""code":"deadline_exceeded""#),
        "{refused}"
    );
    for protocol in PROTOCOLS {
        let client = client_of(protocol, addr);
        let options = CallOptions::default().with_timeout(Duration::from_millis(50));
        let answer = client.whoami_with_options(WhoamiRequest::default(), options);
        let e = answer.await.err().unwrap();
        assert_eq!(e.code, ErrorCode::DeadlineExceeded, "{protocol}");
    }
    assert_eq!(operations.take().len(), 1 + PROTOCOLS.len());
}

#[test]
#[should_panic(expected = "a slot opens once")]
fn a_slot_opens_once() {
    let slot = Slot::starting();
    for _ in 0..2 {
        let state = Arc::new(Mutex::new(Ok(())));
        slot.open(Recording::answering(Ok(whoami())), Ready(state));
    }
}

#[tokio::test]
async fn draining_and_closed_slots_refuse_on_every_protocol() {
    // The reason a client branches on, as it does on the engine's own drain (#416).
    let stopping = OpError {
        reason: Some("engine_stopping".into()),
        kind: ErrorKind::Unavailable,
        message: "the engine is unavailable".into(),
        hint: Some("the engine is stopping".into()),
    };
    for transition in [Slot::drain, Slot::close] {
        let slot = Arc::new(Slot::starting());
        let operations = Recording::answering(Ok(whoami()));
        slot.open(operations.clone(), Ready(Arc::new(Mutex::new(Ok(())))));
        let addr = serve(slot.clone()).await;
        transition(&slot);
        for protocol in PROTOCOLS {
            let response = client_of(protocol, addr)
                .whoami_with_options(WhoamiRequest::default(), bearer())
                .await;
            let error = response.unwrap_err();
            assert_eq!(wire::op_error(&error), Some(stopping.clone()), "{protocol}");
        }
        assert!(operations.take_requests().is_empty());
    }
}

#[tokio::test]
async fn a_held_readiness_probe_refuses_after_drain() {
    use ironflowx_doors::Readiness;
    use tokio::sync::Notify;

    struct Held {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    impl Readiness for Held {
        async fn ready(&self) -> Result<(), WaitingOn> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(())
        }
    }

    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let slot = Arc::new(Slot::starting());
    slot.open(
        Recording::answering(Ok(whoami())),
        Held {
            entered: entered.clone(),
            release: release.clone(),
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, ironflowx_doors::router(slot.clone())).into_future());
    let probe = tokio::spawn(send(addr, "GET /ready", &[], b""));
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    slot.drain();
    release.notify_one();
    let (head, body) = tokio::time::timeout(Duration::from_secs(5), probe)
        .await
        .unwrap()
        .unwrap();
    assert!(head.starts_with("HTTP/1.0 503 "), "{head}");
    assert_eq!(body, r#"{"ready":false,"waiting_on":"open"}"#);
}

#[tokio::test]
async fn event_read_selectors_reach_the_operations() {
    let (addr, operations) = serving(Ok(whoami())).await;
    for (line, body, request) in [
        (
            "POST /ironflowx.v1.EventService/GetEvent",
            &br#"{"idempotency_key":"order-1:request"}"#[..],
            r#"IdempotencyKey("order-1:request")"#,
        ),
        (
            "POST /ironflowx.v1.EventService/ListEvents",
            &br#"{"name":"order.placed"}"#[..],
            r#"ListEventsRequest { limit: None, cursor: None, name: Some("order.placed") }"#,
        ),
    ] {
        let (head, body) = send(addr, line, &[JSON], body).await;
        assert!(head.starts_with("HTTP/1.0 200 "), "{head}\n{body}");
        assert_eq!(operations.take_requests(), [request], "{line}");
    }
}

#[tokio::test]
async fn get_event_refuses_both_selectors_or_neither() {
    let (addr, operations) = serving(Ok(whoami())).await;
    let both = wire::GetEventRequest {
        event_id: Some(String::new()),
        idempotency_key: Some("order-1:request".into()),
        ..Default::default()
    };
    for protocol in PROTOCOLS {
        let client = events_of(protocol, addr);
        for request in [wire::GetEventRequest::default(), both.clone()] {
            let err = client.get_event(request).await.err().unwrap();
            assert_eq!(err.code, ErrorCode::InvalidArgument, "{protocol}");
            assert_eq!(
                wire::op_error(&err),
                Some(invalid(
                    "supply exactly one of event_id and idempotency_key"
                )),
                "{protocol}",
            );
        }
    }
    assert!(operations.take_requests().is_empty());
}
