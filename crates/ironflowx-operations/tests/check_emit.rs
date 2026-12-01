//! `check_emit` answers as an emit does, without a submit (D120): for each event rule's refusal,
//! and for every limit at its edge, it agrees with the engine on the whole error.

use ironflowx_cell::ManualClock;
use ironflowx_core::limits::{
    MAX_BATCH_BYTES, MAX_BATCH_EVENTS, MAX_DATA_BYTES, MAX_EVENT_NAME_BYTES,
    MAX_IDEMPOTENCY_KEY_BYTES, MAX_METADATA_BYTES,
};
use ironflowx_core::{ContentType, ErrorKind, Timestamp};
use ironflowx_operations::{Engine, check_emit};
use ironflowx_proto::{Call, EmitBatchRequest, EmitRequest, Operations};

fn named(name: &str) -> EmitRequest {
    EmitRequest {
        content_type: None,
        name: name.into(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    }
}

fn with_data(data: &[u8]) -> EmitRequest {
    EmitRequest {
        data: Some(data.to_vec()),
        ..named("a.b")
    }
}

fn event_stream(data: &[u8]) -> EmitRequest {
    EmitRequest {
        content_type: Some(ContentType::EventStream),
        ..with_data(data)
    }
}

fn with_metadata(metadata: &str) -> EmitRequest {
    EmitRequest {
        metadata: Some(metadata.into()),
        ..named("a.b")
    }
}

fn with_version(version: i64) -> EmitRequest {
    EmitRequest {
        version: Some(version),
        ..named("a.b")
    }
}

fn with_key(key: &str) -> EmitRequest {
    EmitRequest {
        idempotency_key: Some(key.into()),
        ..named("a.b")
    }
}

/// `{"<key>":"aaa…"}` of exactly `size` bytes.
fn blob(key: &str, size: usize) -> String {
    format!(r#"{{"{key}":"{}"}}"#, "a".repeat(size - key.len() - 7))
}

/// What an emit answers: accepted, refused with exactly this message, or refused with a message
/// that starts so, where `serde_json` writes the rest (a line and a column).
#[derive(Debug)]
enum Expect {
    Accepted,
    Is(&'static str, String),
    Starts(&'static str, &'static str),
}

/// Every event rule's refusal, and the accepted edges.
fn cases() -> Vec<(EmitRequest, Expect)> {
    use Expect::{Accepted, Starts};
    let is = |reason, m: &str| Expect::Is(reason, m.to_owned());
    let name_bytes = format!("event name exceeds {MAX_EVENT_NAME_BYTES} bytes");
    let key_bytes =
        format!("idempotency key must be 1 to {MAX_IDEMPOTENCY_KEY_BYTES} bytes with no NUL");
    let control = "event name contains whitespace or a control character";
    let owned = "event name is owned by the engine";
    let version = "event version is outside 1 to 2147483647";
    vec![
        (named("order.placed"), Accepted),
        (named(&"a".repeat(MAX_EVENT_NAME_BYTES)), Accepted),
        (with_data(blob("b", MAX_DATA_BYTES).as_bytes()), Accepted),
        (with_metadata(&blob("t", MAX_METADATA_BYTES)), Accepted),
        (with_version(i64::from(i32::MAX)), Accepted),
        (with_key(&"k".repeat(MAX_IDEMPOTENCY_KEY_BYTES)), Accepted),
        (named(""), is("name_required", "event name is required")),
        (
            named(&"a".repeat(MAX_EVENT_NAME_BYTES + 1)),
            is("name_too_long", &name_bytes),
        ),
        (
            named("a..b"),
            is("name_empty_segment", "event name has an empty segment"),
        ),
        (named("a b"), is("name_invalid_character", control)),
        (named("a\u{1}b"), is("name_invalid_character", control)),
        (named("ironflowx.run.completed"), is("name_reserved", owned)),
        (named("$system"), is("name_reserved", owned)),
        (
            with_data(blob("b", MAX_DATA_BYTES + 1).as_bytes()),
            is("data_too_large", "event data exceeds maximum size"),
        ),
        (
            with_data(b"{\"k\": 1"),
            Starts("invalid_json", "event data is invalid: EOF while parsing"),
        ),
        (
            with_data(b"\"\xff\""),
            Starts("invalid_json", "event data is invalid: invalid unicode"),
        ),
        (
            with_data(br#"{"a": 1, "a": 2}"#),
            Starts(
                "json_duplicate_key",
                "event data is invalid: repeated key at",
            ),
        ),
        (
            with_metadata(r#"{"nested":[{"a":1,"\u0061":2}]}"#),
            Starts(
                "json_duplicate_key",
                "event metadata is invalid: repeated key at",
            ),
        ),
        (
            with_data(br#""x\u0000y""#),
            Starts(
                "json_nul",
                "event data is invalid: NUL in a key or string at",
            ),
        ),
        (
            with_data(br#"{"$redacted": 1}"#),
            Starts(
                "data_reserved_key",
                "event data is invalid: top-level $redacted key at",
            ),
        ),
        (
            with_data(b"0 1"),
            Starts(
                "invalid_json",
                "event data is invalid: trailing characters at",
            ),
        ),
        (
            with_data(b"1e400"),
            Starts(
                "invalid_json",
                "event data is invalid: number out of range at",
            ),
        ),
        (
            with_data(format!("{}{}", "[".repeat(128), "]".repeat(128)).as_bytes()),
            Starts(
                "invalid_json",
                "event data is invalid: recursion limit exceeded at",
            ),
        ),
        (
            with_metadata(&blob("t", MAX_METADATA_BYTES + 1)),
            is("metadata_too_large", "event metadata exceeds maximum size"),
        ),
        (
            with_metadata("{"),
            Starts(
                "invalid_json",
                "event metadata is invalid: EOF while parsing",
            ),
        ),
        (
            with_metadata("[1]"),
            is("metadata_not_object", "event metadata is not a JSON object"),
        ),
        (with_version(0), is("version_out_of_range", version)),
        (
            with_version(i64::from(i32::MAX) + 1),
            is("version_out_of_range", version),
        ),
        (with_key(""), is("invalid_idempotency_key", &key_bytes)),
        (
            with_key(&"k".repeat(MAX_IDEMPOTENCY_KEY_BYTES + 1)),
            is("invalid_idempotency_key", &key_bytes),
        ),
        (with_key("k\0"), is("invalid_idempotency_key", &key_bytes)),
        (
            event_stream(br#"{"$redacted": 1, "$redacted": 2"#),
            Accepted,
        ),
        (event_stream(&[b'a'; MAX_DATA_BYTES]), Accepted),
        (
            event_stream(&[b'a'; MAX_DATA_BYTES + 1]),
            is("data_too_large", "event data exceeds maximum size"),
        ),
        (
            event_stream(b"data: \xff"),
            is("data_not_utf8", "event data is not UTF-8"),
        ),
        (
            event_stream(b"data: \0"),
            is("data_nul", "event data contains NUL"),
        ),
    ]
}

#[tokio::test]
async fn check_emit_answers_as_an_emit_does() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(dir.path(), clock, None).await.unwrap();
    let (engine, cx) = (opened.engine, Call::with_key(opened.minted.unwrap()));

    for (req, expected) in cases() {
        let checked = check_emit(&req);
        let emitted = engine.emit(&cx, req.clone()).await.map(drop);
        assert_eq!(checked, emitted, "{:?}", req.name);
        let (reason, message_matches) = match (&checked, &expected) {
            (Ok(()), Expect::Accepted) => continue,
            (Err(e), Expect::Is(reason, want)) => (*reason, &e.message == want),
            (Err(e), Expect::Starts(reason, want)) => (*reason, e.message.starts_with(want)),
            _ => panic!("{checked:?} where {expected:?} was expected"),
        };
        let e = checked.unwrap_err();
        assert!(message_matches, "{e:?} where {expected:?} was expected");
        assert_eq!(
            (e.kind, e.reason.as_deref(), e.hint.as_deref()),
            (ErrorKind::Invalid, Some(reason), None),
        );
        let batch = engine
            .emit_batch(&cx, EmitBatchRequest { items: vec![req] })
            .await
            .unwrap();
        assert_eq!(batch.items, vec![Err(e)]);
    }
    engine.close().await;
}

#[tokio::test]
async fn a_batch_wide_refusal_names_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(Timestamp::from_millis(1_800_000_000_000));
    let opened = Engine::open(dir.path(), clock, None).await.unwrap();
    let (engine, cx) = (opened.engine, Call::with_key(opened.minted.unwrap()));

    let mut items = vec![named("e"); MAX_BATCH_EVENTS + 1];
    let e = engine
        .emit_batch(&cx, EmitBatchRequest { items })
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.reason.as_deref()),
        (ErrorKind::Invalid, Some("batch_too_many_items"))
    );

    let data = blob("b", MAX_DATA_BYTES);
    items = vec![with_data(data.as_bytes()); MAX_BATCH_BYTES / MAX_DATA_BYTES];
    let within_limit = EmitBatchRequest {
        items: items.clone(),
    };
    let answer = engine.emit_batch(&cx, within_limit).await.unwrap();
    assert_eq!(answer.items.len(), items.len());
    assert!(answer.items.iter().all(Result::is_ok));
    items.push(with_data(b"0"));
    let e = engine
        .emit_batch(&cx, EmitBatchRequest { items })
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.reason.as_deref()),
        (ErrorKind::Invalid, Some("batch_too_large"))
    );
    engine.close().await;
}
