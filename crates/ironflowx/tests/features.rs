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

/// A TLS handshake the server answers in plain HTTP says the library's code: the I/O error under
/// it is the TLS library's own, which names no system error. One the server resets says so, though
/// `connectrpc` wraps the system's error in one of its own (#420).
#[cfg(feature = "client-tls")]
#[test]
fn facade_client_tls_failure_says_the_systems_error_or_the_code() {
    use ironflowx::core::ErrorKind;
    use ironflowx::proto::{Call, Operations as _, WhoamiRequest};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for (reset, why) in [(false, "unavailable"), (true, "connection reset")] {
        let e = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("https://{}", listener.local_addr().unwrap());
            tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                // All of the hello, one record: a close with bytes unread would be a reset.
                let mut hello = Vec::new();
                while hello.len() < 5
                    || hello.len() < 5 + usize::from(u16::from_be_bytes([hello[3], hello[4]]))
                {
                    stream.readable().await.unwrap();
                    let mut more = [0; 4096];
                    match stream.try_read(&mut more) {
                        Ok(0) => panic!("the hello ended early"),
                        Ok(n) => hello.extend_from_slice(&more[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(e) => panic!("{e}"),
                    }
                }
                if reset {
                    stream.set_zero_linger().unwrap();
                } else {
                    let answer = b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n";
                    stream.writable().await.unwrap();
                    assert_eq!(stream.try_write(answer).unwrap(), answer.len());
                }
            });
            let client = ironflowx::proto::Client::new(&url).unwrap();
            client.whoami(&Call::anonymous(), WhoamiRequest {}).await
        });
        let e = e.unwrap_err();
        let message = format!("the engine did not answer: {why}");
        assert_eq!((e.kind, e.message), (ErrorKind::Unavailable, message));
    }
}
