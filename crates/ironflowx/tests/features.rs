//! Exercise the facade in isolation: the workspace's CLI enables TLS on the proto client.

#[test]
fn facade_features_are_opt_in() {
    let expected = match std::env::var("IRONFLOWX_FACADE_FEATURES").as_deref() {
        Err(_) => return, // Workspace tests do not prescribe a facade feature selection.
        Ok("none") => (false, false),
        Ok("client") => (true, false),
        Ok("client-tls") => (true, true),
        Ok(other) => panic!("unexpected facade feature selection: {other}"),
    };
    assert_eq!(
        (cfg!(feature = "client"), cfg!(feature = "client-tls")),
        expected,
    );
}

#[test]
fn facade_exports_the_operation_table() {
    mod callback {
        macro_rules! operations {
            ($($service:ident {
                $($method:ident $variant:ident: $request:ty | wire::$wire_request:ident
                    => $answer:ty | $wire_answer:ident, scope $scope:ident, $effect:ident;)*
            })*) => {
                [$($(ironflowx::proto::Operation::$variant,)*)*]
            };
        }

        pub(super) use operations;
    }

    let operations = ironflowx::proto::for_each_operation!(callback::operations);
    assert_eq!(operations.as_slice(), ironflowx::proto::Operation::ALL);
}

#[cfg(feature = "client")]
#[test]
fn facade_client_supports_http() {
    assert!(ironflowx::proto::Client::new("http://127.0.0.1:8080").is_ok());
}

#[cfg(feature = "client")]
#[test]
fn facade_client_supports_https_only_with_tls() {
    let Ok(features) = std::env::var("IRONFLOWX_FACADE_FEATURES") else {
        return; // Workspace builds may enable TLS through another crate.
    };
    assert_eq!(
        ironflowx::proto::Client::new("https://127.0.0.1:8080").is_ok(),
        features == "client-tls",
    );
}

/// A direct ledger user reaches every event type the ledger's API names through `cell`, with no
/// `events` module in the facade.
#[test]
fn facade_cell_names_the_ledgers_event_types() {
    use ironflowx::cell::{
        Command, Emit, Event, EventPage, EventSubmission, ItemOutcome, Refusal, Submission,
    };
    fn named(_: Option<(Event, EventPage, ItemOutcome, Refusal)>) {}
    named(None);
    // The check is that this compiles: a ledger caller builds a submission of either rule module
    // from the facade alone.
    let _ = Submission::Events(EventSubmission::Emit(Emit::default()));
    let _ = Submission::Execution(Command::StartRun {
        function: "charge".into(),
        input: None,
        idempotency_key: None,
    });
}

/// A TLS handshake that fails says the library's code, not the `invalid data` of the I/O error
/// the TLS library makes, which names no system error (#420). The server answers in plain HTTP.
#[cfg(feature = "client-tls")]
#[test]
fn facade_client_tls_failure_says_unavailable() {
    use std::io::{Read as _, Write as _};

    use ironflowx::proto::{Call, Operations as _, WhoamiRequest};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut hello = [0; 4096];
        let _ = stream.read(&mut hello);
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n");
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = ironflowx::proto::Client::new(&format!("https://{addr}")).unwrap();
    let e = runtime
        .block_on(client.whoami(&Call::anonymous(), WhoamiRequest {}))
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (
            ironflowx::core::ErrorKind::Unavailable,
            "the engine did not answer: unavailable"
        ),
    );
}
