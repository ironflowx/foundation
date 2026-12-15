//! The wire mapping, at its edges.

use std::num::NonZeroU32;

use buffa::{HasMessageView, Message as _, OwnedView};
use ironflowx_core::{Address, ContentType, ErrorKind, KeyOrigin, Scope, Secret, Timestamp};
use ironflowx_proto::wire::{self, ErrorInfo, Undecodable, WhoamiResponse};
use ironflowx_proto::{
    CreateKeyRequest, CreatedKey, EmitBatchRequest, EmitBatchResponse, EmitRequest, EmitResponse,
    Environment, Event, EventPage, GetEventRequest, KeyInfo, KeyPage, KeyStatus,
    ListEnvironmentsRequest, ListEventsRequest, ListKeysRequest, OpError, Operation,
    RevokeKeyRequest, Whoami, WhoamiRequest,
};

const ID: &str = "0190b5f0-0000-7000-8000-000000000001";

fn whoami(expires_at: Option<i64>) -> Whoami {
    Whoami {
        key_id: Some(ID.parse().unwrap()),
        scopes: [Scope::Write].into(),
        environment: Address::new("default", "main"),
        expires_at: expires_at.map(Timestamp::from_millis),
    }
}

/// D76: 0001-01-01T00:00:00Z and 9999-12-31T23:59:59.999Z, in milliseconds since the epoch.
const FIRST: i64 = -62_135_596_800_000;
const LAST: i64 = 253_402_300_799_999;

#[test]
fn a_time_outside_the_wires_years_is_sent_as_the_nearer_bound() {
    for (stored, seconds, nanos, read) in [
        (0, 0, 0, 0),
        (
            1_800_000_000_123,
            1_800_000_000,
            123_000_000,
            1_800_000_000_123,
        ),
        (-1, -1, 999_000_000, -1),
        (FIRST, -62_135_596_800, 0, FIRST),
        (FIRST - 1, -62_135_596_800, 0, FIRST),
        (i64::MIN, -62_135_596_800, 0, FIRST),
        (LAST, 253_402_300_799, 999_000_000, LAST),
        (LAST + 1, 253_402_300_799, 999_000_000, LAST),
        (i64::MAX, 253_402_300_799, 999_000_000, LAST),
    ] {
        let sent = WhoamiResponse::from(whoami(Some(stored)));
        let time = sent.expires_at.as_option().unwrap();
        assert_eq!((time.seconds, time.nanos), (seconds, nanos), "{stored}");
        assert_eq!(Whoami::try_from(sent), Ok(whoami(Some(read))), "{stored}");
    }
    let sent = WhoamiResponse::from(whoami(None));
    assert!(sent.expires_at.as_option().is_none());
    assert_eq!(Whoami::try_from(sent), Ok(whoami(None)));
}

/// An embedder's call holds no key (D121): its answer, which no door sends, has no key ID.
#[test]
fn a_whoami_without_a_key_has_no_key_id() {
    let sent = Whoami {
        key_id: None,
        ..whoami(None)
    };
    let wire = WhoamiResponse::from(sent.clone());
    assert_eq!(wire.key_id, None);
    assert_eq!(Whoami::try_from(wire), Ok(sent));
}

#[test]
fn an_answer_that_is_not_what_the_proto_says_does_not_decode() {
    let good = || WhoamiResponse::from(whoami(Some(0)));
    let time = |seconds, nanos| {
        let mut a = good();
        let t = a.expires_at.get_or_insert_default();
        (t.seconds, t.nanos) = (seconds, nanos);
        a
    };
    for (why, answer) in [
        (
            "an empty key ID",
            WhoamiResponse {
                key_id: Some(String::new()),
                ..good()
            },
        ),
        (
            "a key ID in another spelling",
            WhoamiResponse {
                key_id: Some(ID.to_uppercase()),
                ..good()
            },
        ),
        (
            "a scope no key holds",
            WhoamiResponse {
                scopes: vec!["read".into(), "own".into()],
                ..good()
            },
        ),
        (
            "an address with no slash",
            WhoamiResponse {
                environment: "main".into(),
                ..good()
            },
        ),
        ("a fraction finer than a millisecond", time(0, 1)),
        ("a fraction finer than a millisecond", time(0, 999_999)),
        ("a negative fraction", time(0, -1)),
        ("a negative fraction", time(0, -1_000_000)),
        ("a second of fraction", time(0, 1_000_000_000)),
        ("a time before year 1", time(FIRST / 1_000 - 1, 999_000_000)),
        ("a time after year 9999", time(LAST / 1_000 + 1, 0)),
        ("a time no i64 holds", time(i64::MAX, 0)),
        ("a time no i64 holds", time(i64::MIN, 0)),
    ] {
        assert_eq!(Whoami::try_from(answer), Err(Undecodable), "{why}");
    }
    let edge = time(LAST / 1_000, 999_000_000);
    assert_eq!(Whoami::try_from(edge), Ok(whoami(Some(LAST))));
}

/// SRV-2: the descriptor names each operation and marks the reads.
#[test]
fn the_protos_methods_are_the_operations() {
    use prost_reflect::prost_types::method_options::IdempotencyLevel;

    let pool = prost_reflect::DescriptorPool::decode(wire::FILE_DESCRIPTOR_SET).unwrap();
    let mut methods = Vec::new();
    for service in pool.services() {
        for method in service.methods() {
            let name = format!("{}/{}", service.full_name(), method.name());
            let reads = method
                .method_descriptor_proto()
                .options
                .as_ref()
                .is_some_and(|opts| opts.idempotency_level() == IdempotencyLevel::NoSideEffects);
            methods.push((name, reads));
        }
    }
    methods.sort_unstable();
    let mut rpcs: Vec<_> = Operation::ALL
        .iter()
        .map(|op| (op.rpc().to_owned(), !op.changes_state()))
        .collect();
    rpcs.sort_unstable();
    assert_eq!(methods, rpcs);
}

/// D54: what the generator and a client read as JSON text: event data and metadata, and the
/// inputs and outputs of runs and steps, and a next's request.
#[test]
fn every_json_value_is_json_text() {
    let pool = prost_reflect::DescriptorPool::decode(wire::FILE_DESCRIPTOR_SET).unwrap();
    let option = pool.get_extension_by_name("ironflowx.v1.json_text");
    let option = option.unwrap();
    let mut fields: Vec<_> = pool
        .all_messages()
        .flat_map(|m| m.fields().collect::<Vec<_>>())
        .filter(|f| f.options().get_extension(&option).as_bool() == Some(true))
        .map(|f| (f.full_name().to_owned(), f.supports_presence()))
        .collect();
    fields.sort();
    let expected = [
        "ironflowx.v1.BeginStepRequest.input",
        "ironflowx.v1.Claim.input",
        "ironflowx.v1.CompleteRunRequest.output",
        "ironflowx.v1.CompleteStepRequest.output",
        "ironflowx.v1.EmitRequest.data",
        "ironflowx.v1.EmitRequest.metadata",
        "ironflowx.v1.Event.data",
        "ironflowx.v1.Event.metadata",
        "ironflowx.v1.JournalCarried.input",
        "ironflowx.v1.JournalCarried.output",
        "ironflowx.v1.JournalCompleted.output",
        "ironflowx.v1.JournalCreated.input",
        "ironflowx.v1.JournalForked.input",
        "ironflowx.v1.JournalStepBegan.input",
        "ironflowx.v1.JournalStepCompleted.output",
        "ironflowx.v1.Next.request",
        "ironflowx.v1.Run.input",
        "ironflowx.v1.Run.output",
        "ironflowx.v1.StartRunRequest.input",
        "ironflowx.v1.StepCompleted.output",
    ];
    assert_eq!(fields, expected.map(|name| (name.to_owned(), true)));
}

fn event() -> Event {
    Event {
        content_type: None,
        event_id: ID.parse().unwrap(),
        name: "a".into(),
        data: b"null".to_vec(),
        metadata: None,
        version: 1,
        idempotency_key: None,
        time: Timestamp::from_millis(0),
        emitted_by: format!("key:{ID}").parse().unwrap(),
    }
}

/// D54, D76.
#[test]
fn an_event_crosses_whole_but_for_its_times_bound() {
    for (stored, shown) in [(i64::MIN, FIRST), (i64::MAX, LAST), (1, 1)] {
        let sent = Event {
            data: "{ \"é\" : [1.0,\n2] }".into(),
            metadata: Some("{}".into()),
            version: i64::from(i32::MAX),
            idempotency_key: Some(String::new()),
            time: Timestamp::from_millis(stored),
            emitted_by: "embedder:a b".parse().unwrap(),
            ..event()
        };
        let expected = Event {
            time: Timestamp::from_millis(shown),
            ..sent.clone()
        };
        let one = wire::Event::from(sent.clone());
        assert_eq!(one.data.as_deref(), Some("{ \"é\" : [1.0,\n2] }"));
        assert_eq!(Event::try_from(one), Ok(expected.clone()));
        let page = EventPage {
            events: vec![sent, event()],
            next: Some(String::new()),
        };
        let got = EventPage::try_from(wire::ListEventsResponse::from(page)).unwrap();
        assert_eq!(got.events, [expected, event()]);
        assert_eq!(got.next.as_deref(), Some(""));
    }
    let page = EventPage {
        events: vec![],
        next: None,
    };
    let sent = wire::ListEventsResponse::from(page.clone());
    assert_eq!(EventPage::try_from(sent), Ok(page));
}

/// D138: a content type crosses as its MIME type, both ways; none crosses as none.
#[test]
fn a_content_type_crosses_as_its_mime_type() {
    let sent = Event {
        data: b"data: x\n\n".to_vec(),
        content_type: Some(ContentType::EventStream),
        ..event()
    };
    let one = wire::Event::from(sent.clone());
    assert_eq!(one.content_type.as_deref(), Some("text/event-stream"));
    assert_eq!(Event::try_from(one), Ok(sent));
    assert_eq!(wire::Event::from(event()).content_type, None);
    let emit = EmitRequest {
        name: "a".into(),
        data: Some(b"data: x\n\n".to_vec()),
        content_type: Some(ContentType::EventStream),
        ..EmitRequest::default()
    };
    let one = wire::EmitRequest::try_from(emit.clone()).unwrap();
    assert_eq!(one.content_type.as_deref(), Some("text/event-stream"));
    assert_eq!(EmitRequest::try_from(one), Ok(emit));
}

/// D138: absent is JSON's one spelling, and any text but a listed MIME type is refused, a
/// batch whole; an event that holds one does not decode.
#[test]
fn an_unknown_content_type_is_invalid_and_does_not_decode() {
    let refused = OpError {
        reason: Some("content_type_unknown".into()),
        kind: ErrorKind::Invalid,
        message: "unknown content type".into(),
        hint: Some("omit content_type for JSON data, or send text/event-stream".into()),
    };
    for text in [
        "application/json",
        "text/event-stream; charset=utf-8",
        "Text/Event-Stream",
        "application/octet-stream",
        "",
    ] {
        let emit = wire::EmitRequest {
            name: "a".into(),
            content_type: Some(text.into()),
            ..Default::default()
        };
        assert_eq!(
            EmitRequest::try_from(emit.clone()),
            Err(refused.clone()),
            "{text}"
        );
        let batch = wire::EmitBatchRequest {
            items: vec![wire::EmitRequest::default(), emit],
            ..Default::default()
        };
        assert_eq!(
            EmitBatchRequest::try_from(batch),
            Err(refused.clone()),
            "{text}"
        );
        let mut event = wire::Event::from(event());
        event.content_type = Some(text.into());
        assert_eq!(Event::try_from(event), Err(Undecodable), "{text}");
    }
}

/// No engine stores one (LED-5); what says so holds none of it.
#[test]
fn an_event_that_is_not_utf8_is_not_sent() {
    let bytes = b"secret \xff".to_vec();
    let data = Event {
        data: bytes.clone(),
        ..event()
    };
    let metadata = Event {
        metadata: Some(bytes),
        ..event()
    };
    for event in [data, metadata] {
        let sent = std::panic::catch_unwind(|| wire::Event::from(event));
        let message = sent.unwrap_err();
        let message = message.downcast_ref::<&str>();
        assert_eq!(message, Some(&"a stored event is not UTF-8 (LED-5)"));
    }
}

#[test]
fn an_event_that_is_not_what_the_proto_says_does_not_decode() {
    let changes: [fn(&mut wire::Event); 7] = [
        |e| e.event_id = ID.to_uppercase(),
        |e| e.event_id.clear(),
        |e| e.data = None,
        |e| e.time = None.into(),
        |e| e.time.get_or_insert_default().nanos = 1,
        |e| e.emitted_by.clear(),
        |e| e.emitted_by = ID.into(),
    ];
    for (i, change) in changes.into_iter().enumerate() {
        let mut one = wire::Event::from(event());
        change(&mut one);
        let page = wire::ListEventsResponse {
            events: vec![wire::Event::from(event()), one.clone()],
            ..Default::default()
        };
        assert_eq!(Event::try_from(one), Err(Undecodable), "{i}");
        assert_eq!(EventPage::try_from(page), Err(Undecodable), "{i}");
    }
}

/// SRV-3: an item's error is whole, and a result that is neither is none.
#[test]
fn a_batchs_results_cross_whole() {
    let ok = |duplicate| EmitResponse {
        event_id: ID.parse().unwrap(),
        duplicate,
    };
    let e = OpError {
        reason: Some("future_code".into()),
        kind: ErrorKind::ResourceExhausted,
        message: String::new(),
        hint: Some(String::new()),
    };
    for items in [
        vec![],
        vec![Ok(ok(false)), Err(e.clone()), Ok(ok(true)), Err(e)],
    ] {
        let sent = EmitBatchResponse { items };
        let wire = wire::EmitBatchResponse::from(sent.clone());
        assert_eq!(EmitBatchResponse::try_from(wire), Ok(sent));
    }
    for (i, result) in [
        None,
        wire::EmitResponse::default().into(),
        ErrorInfo::default().into(),
    ]
    .into_iter()
    .enumerate()
    {
        let item = |result| wire::EmitBatchItem {
            result,
            ..Default::default()
        };
        let answer = wire::EmitBatchResponse {
            items: vec![
                item(wire::EmitResponse::from(ok(true)).into()),
                item(result),
            ],
            ..Default::default()
        };
        let got = EmitBatchResponse::try_from(answer);
        assert_eq!(got, Err(Undecodable), "{i}");
    }
    let sent = wire::EmitResponse::from(ok(true));
    assert_eq!(EmitResponse::try_from(sent), Ok(ok(true)));
    let none = wire::EmitResponse::default();
    assert_eq!(EmitResponse::try_from(none), Err(Undecodable));
}

/// D74: text as it is, or nothing of it.
#[test]
fn an_emit_crosses_byte_for_byte_or_is_invalid() {
    let none = EmitRequest {
        content_type: None,
        name: String::new(),
        data: None,
        metadata: None,
        version: None,
        idempotency_key: None,
    };
    let full = EmitRequest {
        content_type: None,
        name: "é\0".into(),
        data: Some(" not\tJSON \0".into()),
        metadata: Some(vec![]),
        version: Some(i64::MIN),
        idempotency_key: Some(String::new()),
    };
    for sent in [none.clone(), full.clone()] {
        let wire = wire::EmitRequest::try_from(sent.clone()).unwrap();
        assert_eq!(EmitRequest::try_from(wire), Ok(sent));
    }
    for items in [vec![], vec![none.clone(), full]] {
        let sent = EmitBatchRequest { items };
        let wire = wire::EmitBatchRequest::try_from(sent.clone()).unwrap();
        assert_eq!(EmitBatchRequest::try_from(wire), Ok(sent));
    }
    // An unpaired surrogate, an overlong NUL, a character cut short, one past the last.
    for bytes in [
        &b"\xff\xfe"[..],
        b"\xed\xa0\x80",
        b"\xc0\x80",
        b"a\xc3",
        b"\xf4\x90\x80\x80",
    ] {
        let data = EmitRequest {
            data: Some(bytes.to_vec()),
            ..none.clone()
        };
        let metadata = EmitRequest {
            metadata: Some(bytes.to_vec()),
            ..none.clone()
        };
        for (bad, message) in [
            (data, "event data is not UTF-8"),
            (metadata, "event metadata is not UTF-8"),
        ] {
            let refused = OpError {
                reason: None,
                kind: ErrorKind::Invalid,
                message: message.into(),
                hint: None,
            };
            let got = wire::EmitRequest::try_from(bad.clone());
            assert_eq!(got, Err(refused.clone()));
            let items = vec![none.clone(), bad];
            let got = wire::EmitBatchRequest::try_from(EmitBatchRequest { items });
            assert_eq!(got, Err(refused));
        }
    }
}

const KEY: &str =
    "ixk_0190b5f0-0000-7000-8000-000000000001_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn info() -> KeyInfo {
    KeyInfo {
        key_id: ID.parse().unwrap(),
        label: None,
        scopes: [Scope::Read].into(),
        origin: KeyOrigin::Created,
        created_by: Some("key:0190b5f0-0000-7000-8000-000000000002".parse().unwrap()),
        created_at: Timestamp::from_millis(0),
        expires_at: None,
        status: KeyStatus::Active,
    }
}

fn created() -> CreatedKey {
    CreatedKey {
        key: Secret::new(KEY.to_owned()),
        info: info(),
    }
}

fn environment() -> Environment {
    Environment {
        env: format!("{ID}.00112233445566778899aabbccddeeff")
            .parse()
            .unwrap(),
        name: "main".into(),
        address: Address::new("default", "main"),
        project_id: ID.parse().unwrap(),
        created_at: Timestamp::from_millis(0),
    }
}

/// LED-9, TEN-8, D76.
#[test]
fn an_environment_is_its_reference_and_its_address_prints_back() {
    for (address, read) in [
        (("a", "b/c"), ("a", "b/c")),
        (("a/b", "c"), ("a", "b/c")),
        (("", ""), ("", "")),
    ] {
        for (stored, shown) in [(0, 0), (i64::MAX, LAST), (i64::MIN, FIRST)] {
            let at = |t| Timestamp::from_millis(t);
            let sent = Environment {
                address: Address::new(address.0, address.1),
                created_at: at(stored),
                ..environment()
            };
            let answer = wire::ListEnvironmentsResponse::from(vec![sent.clone(), environment()]);
            assert_eq!(
                answer.environments[0].env,
                "0190b5f0-0000-7000-8000-000000000001.00112233445566778899aabbccddeeff"
            );
            let text = format!("{}/{}", address.0, address.1);
            assert_eq!(answer.environments[0].address, text);
            let got = Vec::<Environment>::try_from(answer).unwrap();
            assert_eq!(got[0].address.to_string(), text);
            let expected = Environment {
                address: Address::new(read.0, read.1),
                created_at: at(shown),
                ..sent
            };
            assert_eq!(got, [expected, environment()]);
        }
    }
}

#[test]
fn an_environment_that_is_not_what_the_proto_says_does_not_decode() {
    let decode = |change: fn(&mut wire::Environment)| {
        let mut answer = wire::ListEnvironmentsResponse::from(vec![environment()]);
        change(&mut answer.environments[0]);
        Vec::<Environment>::try_from(answer)
    };
    assert_eq!(decode(|_| {}), Ok(vec![environment()]));
    let changes: [fn(&mut wire::Environment); 6] = [
        // A bare ID (LED-9).
        |e| e.env = ID.into(),
        |e| e.env.clear(),
        |e| e.address = "main".into(),
        |e| e.project_id = ID.to_uppercase(),
        |e| e.created_at = None.into(),
        |e| e.created_at.get_or_insert_default().nanos = 1,
    ];
    for (i, change) in changes.into_iter().enumerate() {
        assert_eq!(decode(change), Err(Undecodable), "{i}");
    }
}

#[test]
fn a_keys_information_crosses_whole() {
    for (origin, text) in [
        (KeyOrigin::Minted, "minted"),
        (KeyOrigin::Seed, "seed"),
        (KeyOrigin::Recovered, "recovered"),
        (KeyOrigin::Created, "created"),
    ] {
        let sent = KeyInfo { origin, ..info() };
        let wire = wire::KeyInfo::from(sent.clone());
        assert_eq!(wire.origin, text);
        assert_eq!(KeyInfo::try_from(wire), Ok(sent));
    }
    for (status, text) in [
        (KeyStatus::Active, "active"),
        (KeyStatus::Expired, "expired"),
        (KeyStatus::Revoked, "revoked"),
    ] {
        let sent = KeyInfo { status, ..info() };
        let wire = wire::KeyInfo::from(sent.clone());
        assert_eq!(wire.status, text);
        assert_eq!(KeyInfo::try_from(wire), Ok(sent));
    }
    // A creating key by its bare ID, as since 0.2; an embedder by its `embedder:<name>` (D121).
    for (created_by, text) in [
        (
            info().created_by,
            Some("0190b5f0-0000-7000-8000-000000000002"),
        ),
        (
            Some("embedder:app é".parse().unwrap()),
            Some("embedder:app é"),
        ),
        (None, None),
    ] {
        let sent = KeyInfo {
            created_by,
            ..info()
        };
        let wire = wire::KeyInfo::from(sent.clone());
        assert_eq!(wire.created_by.as_deref(), text);
        assert_eq!(KeyInfo::try_from(wire), Ok(sent));
    }
    // D76, in each of its times.
    for (stored, shown) in [(i64::MIN, FIRST), (i64::MAX, LAST), (1, 1)] {
        let at = |t| Timestamp::from_millis(t);
        let sent = KeyInfo {
            label: Some(String::new()),
            created_at: at(stored),
            expires_at: Some(at(stored)),
            ..info()
        };
        let expected = KeyInfo {
            created_at: at(shown),
            expires_at: Some(at(shown)),
            ..sent.clone()
        };
        let page = KeyPage {
            keys: vec![sent, info()],
            next: Some(String::new()),
        };
        let got = KeyPage::try_from(wire::ListKeysResponse::from(page)).unwrap();
        assert_eq!(got.keys, [expected, info()]);
        assert_eq!(got.next.as_deref(), Some(""));
    }
}

#[test]
fn a_key_that_is_not_what_the_proto_says_does_not_decode() {
    let changes: [fn(&mut wire::KeyInfo); 12] = [
        |k| k.key_id = ID.to_uppercase(),
        |k| k.scopes.push("own".into()),
        |k| k.origin = "Minted".into(),
        |k| k.origin.clear(),
        |k| k.status = "unknown".into(),
        |k| k.created_by = Some(String::new()),
        // A key's creator is its bare ID; an embedder's name is checked as a stored one is.
        |k| k.created_by = Some("key:0190b5f0-0000-7000-8000-000000000002".into()),
        |k| k.created_by = Some("embedder:".into()),
        |k| k.created_by = Some("embedder:a\nb".into()),
        |k| k.created_at = None.into(),
        |k| k.created_at.get_or_insert_default().nanos = 1,
        |k| k.expires_at.get_or_insert_default().nanos = -1,
    ];
    for (i, change) in changes.into_iter().enumerate() {
        let page = KeyPage {
            keys: vec![info()],
            next: None,
        };
        let mut page = wire::ListKeysResponse::from(page);
        change(&mut page.keys[0]);
        assert_eq!(KeyPage::try_from(page), Err(Undecodable), "{i}");
        let mut answer = wire::CreateKeyResponse::from(created());
        change(answer.info.get_or_insert_default());
        assert_eq!(CreatedKey::try_from(answer).err(), Some(Undecodable), "{i}");
    }
    let changes: [fn(&mut wire::CreateKeyResponse); 8] = [
        |a| a.info = None.into(),
        // No key, or one no engine accepts (D46).
        |a| a.key.clear(),
        |a| a.key = "x".into(),
        |a| a.key.push('A'),
        |a| a.key.truncate(83),
        |a| a.key.replace_range(0..4, "IXK_"),
        |a| a.key.replace_range(41..42, "+"),
        // One of another ID.
        |a| a.key.replace_range(39..40, "2"),
    ];
    for (i, change) in changes.into_iter().enumerate() {
        let mut answer = wire::CreateKeyResponse::from(created());
        change(&mut answer);
        assert_eq!(CreatedKey::try_from(answer).err(), Some(Undecodable), "{i}");
    }
}

/// D46: 43 characters hold 258 bits, so a key's last one has 2 that are zero.
#[test]
fn a_created_key_ends_as_credentials_take_it() {
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let taken: String = alphabet
        .chars()
        .filter(|last| {
            let mut answer = wire::CreateKeyResponse::from(created());
            answer.key.replace_range(83..84, &last.to_string());
            CreatedKey::try_from(answer).is_ok()
        })
        .collect();
    let multiples_of_4: String = alphabet.chars().step_by(4).collect();
    assert_eq!(taken, multiples_of_4);
}

/// TEN-3: the message that holds a key, its views included, prints none.
#[test]
fn a_create_key_answer_prints_no_key() {
    let answer = wire::CreateKeyResponse::from(created());
    let bytes = answer.encode_to_vec();
    assert!(bytes.windows(KEY.len()).any(|w| w == KEY.as_bytes()));
    let view = wire::CreateKeyResponse::decode_view(&bytes).unwrap();
    assert_eq!(view.key, KEY);
    let owned =
        OwnedView::<<wire::CreateKeyResponse as HasMessageView>::View<'static>>::from_owned(
            &answer,
        )
        .unwrap();
    for shown in [
        format!("{answer:?}"),
        format!("{answer:#?}"),
        format!("{view:?}"),
        format!("{owned:?}"),
    ] {
        // The secret, the part after the ID, which the rest prints.
        assert!(!shown.contains(&KEY[41..]), "{shown}");
        assert!(!shown.contains("ixk_"), "{shown}");
        assert!(shown.contains(ID), "{shown}");
    }
    let read = CreatedKey::try_from(answer).unwrap();
    assert_eq!(read.key.expose(), KEY);
    assert_eq!(read.info, info());
}

#[test]
fn a_request_crosses_whole_or_is_invalid() {
    for sent in [
        CreateKeyRequest::default(),
        CreateKeyRequest {
            scopes: [Scope::Read, Scope::Admin].into(),
            expires_at: Some(Timestamp::from_millis(FIRST)),
            label: Some(String::new()),
            if_label_absent: true,
        },
        CreateKeyRequest {
            expires_at: Some(Timestamp::from_millis(LAST)),
            ..Default::default()
        },
    ] {
        let wire = wire::CreateKeyRequest::try_from(sent.clone()).unwrap();
        assert_eq!(CreateKeyRequest::try_from(wire), Ok(sent));
    }
    // A bound in place of the time asked for would be another expiry.
    for outside in [FIRST - 1, LAST + 1, i64::MIN, i64::MAX] {
        let sent = CreateKeyRequest {
            expires_at: Some(Timestamp::from_millis(outside)),
            ..Default::default()
        };
        let refused = OpError {
            reason: None,
            kind: ErrorKind::Invalid,
            message: "a time is in whole milliseconds and in years 0001 to 9999".into(),
            hint: None,
        };
        assert_eq!(wire::CreateKeyRequest::try_from(sent), Err(refused));
    }
    for (limit, cursor) in [
        (None, None),
        (NonZeroU32::new(1), Some("")),
        (Some(NonZeroU32::MAX), Some("x")),
    ] {
        let cursor = cursor.map(str::to_owned);
        let label = limit.map(|_| "clé".to_owned());
        let sent = ListKeysRequest {
            limit,
            cursor,
            label,
        };
        let wire = wire::ListKeysRequest::try_from(sent.clone()).unwrap();
        assert_eq!(ListKeysRequest::try_from(wire), Ok(sent));
    }
    for (limit, cursor) in [
        (None, None),
        (NonZeroU32::new(1), Some("")),
        (Some(NonZeroU32::MAX), Some("x")),
    ] {
        let cursor = cursor.map(str::to_owned);
        let sent = ListEventsRequest {
            limit,
            cursor,
            name: None,
        };
        let wire = wire::ListEventsRequest::try_from(sent.clone()).unwrap();
        assert_eq!(ListEventsRequest::try_from(wire), Ok(sent));
    }
    for event_id in ["", ID, "no ID"] {
        let event_id = event_id.to_owned();
        let sent = GetEventRequest::EventId(event_id);
        let wire = wire::GetEventRequest::try_from(sent.clone()).unwrap();
        assert_eq!(GetEventRequest::try_from(wire), Ok(sent));
    }
    let key = "order-1:request";
    let sent = GetEventRequest::IdempotencyKey(key.into());
    let wire = wire::GetEventRequest::try_from(sent.clone()).unwrap();
    assert_eq!(wire.idempotency_key.as_deref(), Some(key));
    assert_eq!(GetEventRequest::try_from(wire), Ok(sent));
    for key_id in ["", ID, "no ID"] {
        let key_id = key_id.to_owned();
        let sent = RevokeKeyRequest { key_id };
        let wire = wire::RevokeKeyRequest::try_from(sent.clone()).unwrap();
        assert_eq!(RevokeKeyRequest::try_from(wire), Ok(sent));
    }
    let wire = wire::WhoamiRequest::try_from(WhoamiRequest {}).unwrap();
    assert_eq!(WhoamiRequest::try_from(wire), Ok(WhoamiRequest {}));
    let sent = ListEnvironmentsRequest {};
    let wire = wire::ListEnvironmentsRequest::try_from(sent.clone()).unwrap();
    assert_eq!(ListEnvironmentsRequest::try_from(wire), Ok(sent));
}

#[test]
fn an_error_info_names_a_kind_by_its_text() {
    for (kind, text) in [
        (ErrorKind::Invalid, "invalid"),
        (ErrorKind::Unauthenticated, "unauthenticated"),
        (ErrorKind::PermissionDenied, "permission_denied"),
        (ErrorKind::NotFound, "not_found"),
        (ErrorKind::Unknown, "unknown"),
        (ErrorKind::ResourceExhausted, "resource_exhausted"),
        (ErrorKind::Unavailable, "unavailable"),
        (ErrorKind::Internal, "internal"),
        (ErrorKind::Conflict, "conflict"),
    ] {
        let e = OpError {
            reason: None,
            kind,
            message: "m".into(),
            hint: Some("h".into()),
        };
        let info = ErrorInfo::from(&e);
        assert_eq!((&*info.kind, &*info.message), (text, "m"));
        assert_eq!(info.hint.as_deref(), Some("h"));
        assert_eq!(OpError::try_from(info), Ok(e));
    }
    for unknown in ["", "Invalid", "invalid_argument", "failed_precondition"] {
        let info = ErrorInfo {
            kind: unknown.into(),
            ..ErrorInfo::default()
        };
        assert_eq!(OpError::try_from(info), Err(Undecodable), "{unknown}");
    }
}

/// protocol.md's Errors (#416): a row for each kind, and no other, naming its `ErrorInfo.kind`,
/// Connect code and HTTP status as the wire sends them.
#[test]
fn the_protocol_page_lists_each_kind_as_the_wire_sends_it() {
    // Each kind's successor in `ErrorKind::ALL`, round to the first: a new kind fails to compile
    // here, and, put in the round, as the kind before it must now point at it, is a kind the walk
    // finds and `ALL` must hold.
    let next = |kind| match kind {
        ErrorKind::Invalid => ErrorKind::NotFound,
        ErrorKind::NotFound => ErrorKind::Unknown,
        ErrorKind::Unknown => ErrorKind::Unavailable,
        ErrorKind::Unavailable => ErrorKind::Unauthenticated,
        ErrorKind::Unauthenticated => ErrorKind::PermissionDenied,
        ErrorKind::PermissionDenied => ErrorKind::ResourceExhausted,
        ErrorKind::ResourceExhausted => ErrorKind::Internal,
        ErrorKind::Internal => ErrorKind::Conflict,
        ErrorKind::Conflict => ErrorKind::Invalid,
    };
    let mut round = vec![ErrorKind::Invalid];
    loop {
        let after = next(round[round.len() - 1]);
        if round.contains(&after) {
            break;
        }
        round.push(after);
    }
    assert_eq!(round, ErrorKind::ALL);
    let rows: Vec<String> = ErrorKind::ALL
        .into_iter()
        .map(|kind| {
            let e = OpError {
                reason: None,
                kind,
                message: "m".into(),
                hint: None,
            };
            let sent = wire::connect_error(&e);
            format!(
                "| `{kind:?}` | `{}` | `{}` | {} |",
                ErrorInfo::from(&e).kind,
                sent.code.as_str(),
                sent.http_status().as_u16()
            )
        })
        .collect();
    let page = include_str!("../../../docs/protocol.md");
    let errors = page.split("\n## Errors\n").nth(1).unwrap();
    let errors = errors.split("\n## ").next().unwrap();
    let table = errors
        .split("\n\n")
        .find(|p| p.starts_with("| Kind |"))
        .unwrap();
    let listed: Vec<&str> = table.lines().filter(|l| l.starts_with("| `")).collect();
    assert_eq!(listed, rows);
}

/// The error of an answer is its first `ErrorInfo`, whatever else the answer carries.
#[test]
fn an_answer_without_an_error_info_holds_no_error() {
    let e = OpError {
        reason: None,
        kind: ErrorKind::NotFound,
        message: "m".into(),
        hint: None,
    };
    let sent = wire::connect_error(&e);
    assert_eq!(wire::op_error(&sent), Some(e.clone()));
    let mut padded = sent.clone();
    for detail in &mut padded.details {
        let value = detail.value.as_mut().unwrap();
        while !value.len().is_multiple_of(4) {
            value.push('=');
        }
    }
    assert_eq!(wire::op_error(&padded), Some(e));
    let mut other = sent.clone();
    other.details[0].type_url = "google.rpc.ErrorInfo".into();
    assert_eq!(wire::op_error(&other), None);
    let mut empty = sent.clone();
    empty.details[0].value = None;
    assert_eq!(wire::op_error(&empty), None);
    for value in ["!", "Cg"] {
        let mut broken = sent.clone();
        broken.details[0].value = Some(value.into());
        assert_eq!(wire::op_error(&broken), None, "{value}");
    }
}

/// What a key's call sends and receives is byte for byte what it was before the embedder's call
/// (D121), in binary and in JSON: a whoami answer, and a key a key created. The bytes were taken
/// at foundation `44fb45a`, before `key_id` became optional and `created_by` an `Emitter`.
#[test]
fn a_keys_answers_are_the_bytes_they_were() {
    const WHOAMI_BIN: &str = "0a2430313930623566302d303030302d373030302d383030302d303030303030303030303031120577726974651a0c64656661756c742f6d61696e220b0880a4a7da0610c0a9d33a";
    const WHOAMI_JSON: &str = r#"{"key_id":"0190b5f0-0000-7000-8000-000000000001","scopes":["write"],"environment":"default/main","expires_at":"2027-01-15T08:00:00.123Z"}"#;
    const INFO_BIN: &str = "0a2430313930623566302d303030302d373030302d383030302d3030303030303030303030311a04726561642207637265617465642a2430313930623566302d303030302d373030302d383030302d30303030303030303030303232004206616374697665";
    const INFO_JSON: &str = r#"{"key_id":"0190b5f0-0000-7000-8000-000000000001","scopes":["read"],"origin":"created","created_by":"0190b5f0-0000-7000-8000-000000000002","created_at":"1970-01-01T00:00:00Z","status":"active"}"#;
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let unhex = |h: &str| -> Vec<u8> {
        (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap())
            .collect()
    };
    let whoami = whoami(Some(1_800_000_000_123));
    let sent = WhoamiResponse::from(whoami.clone());
    assert_eq!(hex(&sent.encode_to_vec()), WHOAMI_BIN);
    assert_eq!(serde_json::to_string(&sent).unwrap(), WHOAMI_JSON);
    let read: WhoamiResponse = serde_json::from_str(WHOAMI_JSON).unwrap();
    assert_eq!(Whoami::try_from(read), Ok(whoami.clone()));
    let read = WhoamiResponse::decode_from_slice(&unhex(WHOAMI_BIN)).unwrap();
    assert_eq!(Whoami::try_from(read), Ok(whoami));
    let sent = wire::KeyInfo::from(info());
    assert_eq!(hex(&sent.encode_to_vec()), INFO_BIN);
    assert_eq!(serde_json::to_string(&sent).unwrap(), INFO_JSON);
    let read: wire::KeyInfo = serde_json::from_str(INFO_JSON).unwrap();
    assert_eq!(KeyInfo::try_from(read), Ok(info()));
    let read = wire::KeyInfo::decode_from_slice(&unhex(INFO_BIN)).unwrap();
    assert_eq!(KeyInfo::try_from(read), Ok(info()));
}

/// A claim's lease names its run and execution, which the answer also sends: they must agree. A
/// step's recorded output or error is always there, and a run an answer says has ended is
/// completed or failed; an error crosses with its step.
#[test]
fn a_run_answer_that_disagrees_with_itself_does_not_decode() {
    use ironflowx_core::Lease;
    use ironflowx_proto::{
        BeginStepResponse, Claim, CompleteStepResponse, RunEnd, RunError, RunStatus, StepRef,
    };
    let run: ironflowx_core::RunId = ID.parse().unwrap();
    let claim = Claim {
        lease: Lease { run, execution: 2 },
        function: "charge".into(),
        code: "v1".into(),
        input: Some(b"null".to_vec()),
        lease_until: Timestamp::from_millis(0),
        renew_after_seconds: 20,
        event: None,
    };
    let good = || wire::Claim::from(claim.clone());
    assert_eq!(Claim::try_from(good()), Ok(claim.clone()));
    for (why, wire) in [
        (
            "another run",
            wire::Claim {
                run_id: "0190b5f0-0000-7000-8000-000000000002".into(),
                ..good()
            },
        ),
        (
            "another execution",
            wire::Claim {
                execution: 3,
                ..good()
            },
        ),
        (
            "a lease that does not parse",
            wire::Claim {
                lease: "x".into(),
                ..good()
            },
        ),
    ] {
        assert_eq!(Claim::try_from(wire), Err(Undecodable), "{why}");
    }
    let completed = BeginStepResponse::Completed {
        output: b"1".to_vec(),
    };
    let mut wire = wire::BeginStepResponse::from(completed.clone());
    assert_eq!(BeginStepResponse::try_from(wire.clone()), Ok(completed));
    if let Some(wire::begin_step_response::Answer::Completed(c)) = wire.answer.as_mut() {
        c.output = None;
    }
    assert_eq!(BeginStepResponse::try_from(wire), Err(Undecodable));
    let step = CompleteStepResponse::Completed {
        output: b"1".to_vec(),
    };
    let mut wire = wire::CompleteStepResponse::from(step.clone());
    assert_eq!(CompleteStepResponse::try_from(wire.clone()), Ok(step));
    if let Some(wire::complete_step_response::Answer::Completed(c)) = wire.answer.as_mut() {
        c.output = None;
    }
    assert_eq!(CompleteStepResponse::try_from(wire), Err(Undecodable));
    let error = RunError {
        code: Some("ironflowx.unknown_outcome".into()),
        message: "m".into(),
        step: Some(StepRef {
            position: 1,
            name: "email".into(),
        }),
    };
    let failed = BeginStepResponse::Failed {
        error: error.clone(),
    };
    let mut wire = wire::BeginStepResponse::from(failed.clone());
    assert_eq!(BeginStepResponse::try_from(wire.clone()), Ok(failed));
    if let Some(wire::begin_step_response::Answer::Failed(f)) = wire.answer.as_mut() {
        f.error = None.into();
    }
    assert_eq!(BeginStepResponse::try_from(wire), Err(Undecodable));
    let failed = CompleteStepResponse::Failed {
        error: error.clone(),
    };
    let mut wire = wire::CompleteStepResponse::from(failed.clone());
    assert_eq!(CompleteStepResponse::try_from(wire.clone()), Ok(failed));
    if let Some(wire::complete_step_response::Answer::Failed(f)) = wire.answer.as_mut() {
        f.error = None.into();
    }
    assert_eq!(CompleteStepResponse::try_from(wire), Err(Undecodable));
    let end = RunEnd {
        run_id: run,
        status: RunStatus::Failed,
        error: Some(error),
    };
    let decoded = RunEnd::try_from(wire::CompleteRunResponse::from(end.clone()));
    assert_eq!(decoded, Ok(end));
    for (status, ended) in [
        (RunStatus::Completed, true),
        (RunStatus::Failed, true),
        (RunStatus::Queued, false),
        (RunStatus::Running, false),
    ] {
        let end = RunEnd {
            run_id: run,
            status,
            error: None,
        };
        let decoded = RunEnd::try_from(wire::CompleteRunResponse::from(end.clone()));
        assert_eq!(
            decoded,
            if ended { Ok(end) } else { Err(Undecodable) },
            "{status:?}"
        );
    }
}

fn function(name: &str) -> ironflowx_proto::Function {
    ironflowx_proto::Function {
        name: name.into(),
        code: "v1".into(),
        triggers: vec!["order.placed".into()],
        max_attempts: Some(5),
        first_delay_seconds: None,
        max_delay_seconds: None,
        put_at: Timestamp::from_millis(1_800_000_000_000),
        put_by: format!("key:{ID}").parse().unwrap(),
        run_timeout_seconds: Some(86_400),
        step_timeout_seconds: Some(30),
    }
}

/// A page of functions crosses whole, and one function that does not decode spoils the page: none
/// is left out.
#[test]
fn a_page_of_functions_crosses_whole_or_does_not_decode() {
    let page = ironflowx_proto::FunctionPage {
        functions: vec![function("a"), function("b")],
        next: Some("t.b".into()),
    };
    let sent = wire::ListFunctionsResponse::from(page.clone());
    assert_eq!(ironflowx_proto::FunctionPage::try_from(sent), Ok(page));
    let changes: [fn(&mut wire::Function); 3] = [
        |f| f.put_at = None.into(),
        |f| f.put_by.clear(),
        |f| f.put_by = ID.into(),
    ];
    for (i, change) in changes.into_iter().enumerate() {
        let mut bad = wire::Function::from(function("b"));
        change(&mut bad);
        let page = wire::ListFunctionsResponse {
            functions: vec![wire::Function::from(function("a")), bad],
            ..Default::default()
        };
        let got = ironflowx_proto::FunctionPage::try_from(page);
        assert_eq!(got, Err(Undecodable), "{i}");
    }
}

fn summary(event: bool) -> ironflowx_proto::RunSummary {
    ironflowx_proto::RunSummary {
        run_id: ID.parse().unwrap(),
        function: "charge".into(),
        code: "v1".into(),
        status: ironflowx_proto::RunStatus::Failed,
        event_id: event.then(|| ID.parse().unwrap()),
        created_at: Timestamp::from_millis(1_800_000_000_000),
        created_by: format!("key:{ID}").parse().unwrap(),
        due_at: Some(Timestamp::from_millis(1_800_000_000_001)),
        execution: 3,
        lease_until: Some(Timestamp::from_millis(1_800_000_000_002)),
        steps: 2,
        step: Some("pay".into()),
        lost_leases: 1,
        // With its event, a codeless step failure: its step and no code.
        error: Some(ironflowx_proto::ListedError {
            code: (!event).then(|| "ironflowx.executor_lost".into()),
            step: event.then(|| ironflowx_proto::StepRef {
                position: 2,
                name: "pay".into(),
            }),
        }),
        ended_at: Some(Timestamp::from_millis(1_800_000_000_003)),
        body_failures: 4,
    }
}

#[test]
fn a_listed_run_with_a_failed_step_can_have_no_open_step() {
    let page = ironflowx_proto::RunPage {
        runs: vec![ironflowx_proto::RunSummary {
            step: None,
            error: Some(ironflowx_proto::ListedError {
                code: None,
                step: Some(ironflowx_proto::StepRef {
                    position: 2,
                    name: "pay".into(),
                }),
            }),
            ..summary(false)
        }],
        next: None,
    };
    let sent = wire::ListRunsResponse::from(page.clone()).encode_to_vec();
    let received = wire::ListRunsResponse::decode_from_slice(&sent).unwrap();
    assert_eq!(ironflowx_proto::RunPage::try_from(received), Ok(page));
}

/// A change that spoils a listed run on the wire.
type Spoil = fn(&mut wire::RunSummary);

/// A page of runs crosses whole, a run with its event's ID or none, and one run that does not
/// decode spoils the page: none is left out (Astra and Fable, review round 1).
#[test]
fn a_page_of_runs_crosses_whole_or_does_not_decode() {
    let page = ironflowx_proto::RunPage {
        runs: vec![summary(false), summary(true)],
        next: Some("t.7".into()),
    };
    let sent = wire::ListRunsResponse::from(page.clone());
    assert_eq!(ironflowx_proto::RunPage::try_from(sent), Ok(page));
    let changes: [(&str, Spoil); 9] = [
        ("run ID", |r| r.run_id = "x".into()),
        ("status", |r| r.status = "done".into()),
        ("event ID", |r| r.event_id = Some("x".into())),
        ("no creation", |r| r.created_at = None.into()),
        ("creation", |r| {
            r.created_at.get_or_insert_default().nanos = 1
        }),
        ("creator", |r| r.created_by = ID.into()),
        ("due", |r| r.due_at.get_or_insert_default().nanos = 1),
        ("lease", |r| r.lease_until.get_or_insert_default().nanos = 1),
        ("end", |r| r.ended_at.get_or_insert_default().nanos = 1),
    ];
    for (why, change) in changes {
        let mut bad = wire::RunSummary::from(summary(true));
        change(&mut bad);
        let page = wire::ListRunsResponse {
            runs: vec![wire::RunSummary::from(summary(false)), bad],
            ..Default::default()
        };
        let got = ironflowx_proto::RunPage::try_from(page);
        assert_eq!(got, Err(Undecodable), "{why}");
    }
}

/// A journal's request crosses whole, a position of 0 among them, which the engine refuses; a
/// zero limit is refused before it is sent on.
#[test]
fn a_journal_request_crosses_whole() {
    use ironflowx_proto::GetRunJournalRequest;
    for position in [None, Some(0), Some(3)] {
        let req = GetRunJournalRequest {
            run_id: "not an ID".into(),
            position,
            limit: NonZeroU32::new(7),
            cursor: Some("c".into()),
        };
        let sent = wire::GetRunJournalRequest::try_from(req.clone()).unwrap();
        assert_eq!(GetRunJournalRequest::try_from(sent), Ok(req));
    }
    let empty = wire::GetRunJournalRequest::try_from(GetRunJournalRequest::default()).unwrap();
    assert_eq!(
        GetRunJournalRequest::try_from(empty),
        Ok(GetRunJournalRequest::default())
    );
    let zero = wire::GetRunJournalRequest {
        limit: Some(0),
        ..Default::default()
    };
    let e = GetRunJournalRequest::try_from(zero).unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, "a limit is at least 1")
    );
}

/// A list's request crosses whole; a status that is not one of the four, or a zero limit, is
/// refused before it is sent on.
#[test]
fn a_list_of_runs_request_crosses_whole() {
    use ironflowx_proto::{ListRunsRequest, RunStatus};
    for status in [
        RunStatus::Queued,
        RunStatus::Running,
        RunStatus::Completed,
        RunStatus::Failed,
    ] {
        // A code label crosses as sent: the rules refuse one outside them, not the mapping.
        let req = ListRunsRequest {
            function: Some("charge".into()),
            code: Some("v 1".into()),
            status: Some(status),
            event_id: Some("not an ID".into()),
            limit: NonZeroU32::new(7),
            cursor: Some("c".into()),
        };
        let sent = wire::ListRunsRequest::try_from(req.clone()).unwrap();
        assert_eq!(ListRunsRequest::try_from(sent), Ok(req));
    }
    let empty = wire::ListRunsRequest::try_from(ListRunsRequest::default()).unwrap();
    assert_eq!(
        ListRunsRequest::try_from(empty),
        Ok(ListRunsRequest::default())
    );
    for (why, bad, message) in [
        (
            "a status",
            wire::ListRunsRequest {
                status: Some("done".into()),
                ..Default::default()
            },
            "a status is queued, running, completed or failed",
        ),
        (
            "a zero limit",
            wire::ListRunsRequest {
                limit: Some(0),
                ..Default::default()
            },
            "a limit is at least 1",
        ),
    ] {
        let e = ListRunsRequest::try_from(bad).unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, message),
            "{why}"
        );
    }
}

#[test]
fn a_run_with_a_failed_step_can_have_no_open_step() {
    use ironflowx_proto::{Run, RunError, RunStatus, StepRef};

    let run = Run {
        forked_from: None,
        run_id: ID.parse().unwrap(),
        function: "charge".into(),
        code: "v1".into(),
        status: RunStatus::Running,
        input: Some(b"null".to_vec()),
        created_at: Timestamp::from_millis(0),
        created_by: format!("key:{ID}").parse().unwrap(),
        due_at: None,
        execution: 1,
        lease_until: Some(Timestamp::from_millis(60_000)),
        steps: 1,
        step: None,
        output: None,
        ended_at: None,
        deadline: None,
        step_deadline: Some(Timestamp::from_millis(30_000)),
        journal_length: 4,
        lost_leases: 0,
        body_failures: 0,
        error: Some(RunError {
            code: None,
            message: "payment refused".into(),
            step: Some(StepRef {
                position: 1,
                name: "pay".into(),
            }),
        }),
        event_id: None,
    };
    let sent = wire::Run::from(run.clone()).encode_to_vec();
    let received = wire::Run::decode_from_slice(&sent).unwrap();
    assert_eq!(Run::try_from(received), Ok(run));
}

/// A run's event ID, and a claim's event, cross whole; one that does not decode spoils the
/// answer, rather than drop out of it; and a run or a claim carries its event or its input, so one
/// with both, or with neither, does not decode.
#[test]
fn a_runs_event_that_does_not_decode_spoils_the_answer() {
    use ironflowx_core::Lease;
    use ironflowx_proto::{Claim, Event, Run, RunStatus};
    let event_id: ironflowx_core::EventId = ID.parse().unwrap();
    let run = Run {
        forked_from: None,
        run_id: ID.parse().unwrap(),
        function: "charge".into(),
        code: "v1".into(),
        status: RunStatus::Queued,
        input: None,
        created_at: Timestamp::from_millis(0),
        created_by: format!("key:{ID}").parse().unwrap(),
        due_at: Some(Timestamp::from_millis(0)),
        execution: 0,
        lease_until: None,
        steps: 0,
        step: None,
        output: None,
        ended_at: None,
        lost_leases: 0,
        body_failures: 3,
        error: None,
        event_id: Some(event_id),
        deadline: Some(Timestamp::from_millis(3_600_000)),
        step_deadline: None,
        journal_length: 1,
    };
    assert_eq!(Run::try_from(wire::Run::from(run.clone())), Ok(run.clone()));
    let good_run = wire::Run::from(run);
    let mut damaged = good_run.clone();
    damaged.forked_from.get_or_insert_default().run_id = "bad".into();
    assert_eq!(Run::try_from(damaged), Err(Undecodable));
    for (why, wire) in [
        (
            "an event ID that does not parse",
            wire::Run {
                event_id: Some("x".into()),
                ..good_run.clone()
            },
        ),
        (
            "an event ID and an input",
            wire::Run {
                input: Some("null".into()),
                ..good_run.clone()
            },
        ),
        (
            "neither",
            wire::Run {
                event_id: None,
                ..good_run
            },
        ),
    ] {
        assert_eq!(Run::try_from(wire), Err(Undecodable), "{why}");
    }
    let claim = Claim {
        lease: Lease {
            run: ID.parse().unwrap(),
            execution: 1,
        },
        function: "charge".into(),
        code: "v1".into(),
        input: None,
        lease_until: Timestamp::from_millis(0),
        renew_after_seconds: 20,
        event: Some(Event {
            content_type: None,
            event_id,
            name: "order.placed".into(),
            data: b"null".to_vec(),
            metadata: None,
            version: 1,
            idempotency_key: None,
            time: Timestamp::from_millis(0),
            emitted_by: format!("key:{ID}").parse().unwrap(),
        }),
    };
    let good = wire::Claim::from(claim.clone());
    assert_eq!(Claim::try_from(good.clone()), Ok(claim));
    let mut event = good.event.clone().into_option().unwrap();
    event.event_id = "x".into();
    for (why, bad) in [
        (
            "an event that does not decode",
            wire::Claim {
                event: Some(event).into(),
                ..good.clone()
            },
        ),
        (
            "an event and an input",
            wire::Claim {
                input: Some("null".into()),
                ..good.clone()
            },
        ),
        (
            "neither",
            wire::Claim {
                event: None.into(),
                ..good
            },
        ),
    ] {
        assert_eq!(Claim::try_from(bad), Err(Undecodable), "{why}");
    }
}

#[test]
fn a_failure_codes_presence_keeps_the_old_coded_bytes() {
    for (code, mut bytes, json) in [
        (
            Some("e".to_owned()),
            b"\x0a\x01e\x12\x01m".as_slice(),
            serde_json::json!({"code": "e", "message": "m"}),
        ),
        (
            None,
            b"\x12\x01m".as_slice(),
            serde_json::json!({"message": "m"}),
        ),
    ] {
        let error = wire::RunError {
            code,
            message: "m".into(),
            ..wire::RunError::default()
        };
        assert_eq!(error.encode_to_vec(), bytes);
        assert_eq!(wire::RunError::decode(&mut bytes).unwrap(), error);
        assert_eq!(serde_json::to_value(&error).unwrap(), json);
    }
}

#[test]
fn failure_retries_require_a_due_time() {
    use ironflowx_proto::{FailRunResponse, FailStepResponse};

    let due_at = Timestamp::from_millis(1_800_000_002_000);
    let expected = FailStepResponse::Retry { due_at };
    let mut reply = wire::FailStepResponse::from(expected.clone());
    assert_eq!(FailStepResponse::try_from(reply.clone()), Ok(expected));
    let Some(wire::fail_step_response::Answer::Retry(retry)) = reply.answer.as_mut() else {
        panic!("a step retry");
    };
    retry.due_at = None.into();
    assert_eq!(FailStepResponse::try_from(reply), Err(Undecodable));
    let expected = FailRunResponse::Retry { due_at };
    let mut reply = wire::FailRunResponse::from(expected.clone());
    assert_eq!(FailRunResponse::try_from(reply.clone()), Ok(expected));
    let Some(wire::fail_run_response::Answer::Retry(retry)) = reply.answer.as_mut() else {
        panic!("a body retry");
    };
    retry.due_at = None.into();
    assert_eq!(FailRunResponse::try_from(reply), Err(Undecodable));
}

// These bytes model an older sender and one that knows an additional reason.
#[test]
fn a_reason_is_optional_and_open_ended() {
    let old = ErrorInfo::decode_from_slice(b"\x0a\x07invalid").unwrap();
    let future = ErrorInfo::decode_from_slice(b"\x0a\x07invalid\x22\x0bfuture_code").unwrap();
    for (info, reason) in [(old, None), (future, Some("future_code"))] {
        let refused = OpError::try_from(info).unwrap();
        assert_eq!(refused.kind, ErrorKind::Invalid);
        assert_eq!(refused.reason.as_deref(), reason);
        assert_eq!(ErrorInfo::from(&refused).reason.as_deref(), reason);
    }
}

/// A journal entry crosses whole, or does not decode: one kind, its time, a maker that parses,
/// one origin, the fields its kind always has, and flags that agree with the field they repeat.
#[test]
fn a_journal_entry_that_disagrees_with_itself_does_not_decode() {
    use ironflowx_proto::{JournalEntry, JournalKind as K, RunError};
    use wire::journal_entry::Kind;
    let entry = |kind| JournalEntry {
        number: 1,
        at: Timestamp::from_millis(0),
        by: "embedder:app".parse().unwrap(),
        kind,
    };
    let error = RunError {
        code: Some("declined".into()),
        message: "no".into(),
        step: None,
    };
    let at = Timestamp::from_millis(5);
    let created = K::Created {
        function: "charge".into(),
        code: "v1".into(),
        input: Some(b"null".to_vec()),
        event_id: None,
        deadline: Some(at),
    };
    let claimed = K::Claimed {
        execution: 2,
        lease_until: at,
        lost_leases: Some(1),
    };
    let step_completed = K::StepCompleted {
        execution: 1,
        position: 1,
        output: b"1".to_vec(),
    };
    let step_failed = K::StepFailed {
        execution: 1,
        position: 1,
        error: error.clone(),
        attempt: 1,
        due_at: None,
    };
    let body_failed = K::BodyFailed {
        execution: 1,
        error: error.clone(),
        attempt: 1,
        due_at: at,
    };
    let completed = K::Completed {
        execution: 1,
        output: b"1".to_vec(),
    };
    let failed = K::Failed {
        execution: 1,
        error: error.clone(),
        lost_leases: None,
        body_failures: 1,
    };
    // A count of none crosses as itself, not as an absent field.
    let failed_none = K::Failed {
        execution: 1,
        error: error.clone(),
        lost_leases: None,
        body_failures: 0,
    };
    let all = [
        &created,
        &claimed,
        &step_completed,
        &step_failed,
        &body_failed,
        &completed,
        &failed,
        &failed_none,
    ];
    for kind in all {
        let good = entry(kind.clone());
        let wire = wire::JournalEntry::from(good.clone());
        assert_eq!(JournalEntry::try_from(wire), Ok(good));
    }
    let with = |kind: &K, change: &dyn Fn(&mut Kind)| {
        let mut wire = wire::JournalEntry::from(entry(kind.clone()));
        change(wire.kind.as_mut().unwrap());
        wire
    };
    let cases: [(&str, wire::JournalEntry); 14] = [
        (
            "no kind",
            wire::JournalEntry {
                kind: None,
                ..wire::JournalEntry::from(entry(created.clone()))
            },
        ),
        (
            "no time",
            wire::JournalEntry {
                at: None.into(),
                ..wire::JournalEntry::from(entry(created.clone()))
            },
        ),
        (
            "a maker that does not parse",
            wire::JournalEntry {
                by: "nobody".into(),
                ..wire::JournalEntry::from(entry(created.clone()))
            },
        ),
        (
            "both origins",
            with(&created, &|k| {
                if let Kind::Created(c) = k {
                    c.event_id = Some(ID.into());
                }
            }),
        ),
        (
            "neither origin",
            with(&created, &|k| {
                if let Kind::Created(c) = k {
                    c.input = None;
                }
            }),
        ),
        (
            "an event ID that does not parse",
            with(&created, &|k| {
                if let Kind::Created(c) = k {
                    c.input = None;
                    c.event_id = Some("x".into());
                }
            }),
        ),
        (
            "lost_leases without lost_lease",
            with(&claimed, &|k| {
                if let Kind::Claimed(c) = k {
                    c.lost_lease = false;
                }
            }),
        ),
        (
            "lost_lease without lost_leases",
            with(&claimed, &|k| {
                if let Kind::Claimed(c) = k {
                    c.lost_leases = None;
                }
            }),
        ),
        (
            "a step's output missing",
            with(&step_completed, &|k| {
                if let Kind::StepCompleted(c) = k {
                    c.output = None;
                }
            }),
        ),
        (
            "a retried failure marked final",
            with(&step_failed, &|k| {
                if let Kind::StepFailed(f) = k {
                    f.r#final = false;
                }
            }),
        ),
        (
            "a step failure without its error",
            with(&step_failed, &|k| {
                if let Kind::StepFailed(f) = k {
                    f.error = None.into();
                }
            }),
        ),
        (
            "a body failure without its due time",
            with(&body_failed, &|k| {
                if let Kind::BodyFailed(f) = k {
                    f.due_at = None.into();
                }
            }),
        ),
        (
            "a completion without its output",
            with(&completed, &|k| {
                if let Kind::Completed(c) = k {
                    c.output = None;
                }
            }),
        ),
        (
            "a failure without its body failures, as an engine from before them sends it",
            with(&failed, &|k| {
                if let Kind::Failed(f) = k {
                    f.body_failures = None;
                }
            }),
        ),
    ];
    for (why, wire) in cases {
        assert_eq!(JournalEntry::try_from(wire), Err(Undecodable), "{why}");
    }
    // A page crosses whole with its next cursor, and without one.
    for next in [Some("t.r.1".to_owned()), None] {
        let page = ironflowx_proto::RunJournal {
            entries: vec![entry(completed.clone())],
            next,
        };
        let wire = wire::GetRunJournalResponse::from(page.clone());
        assert_eq!(ironflowx_proto::RunJournal::try_from(wire), Ok(page));
    }
}

#[test]
fn fork_journal_entries_validate_ancestry_and_recorded_outcomes() {
    use ironflowx_proto::{JournalEntry, JournalKind, RunJournal};
    use wire::journal_entry::Kind;
    let entry = |kind| JournalEntry {
        number: 1,
        at: Timestamp::from_millis(1000),
        by: "embedder:app".parse().unwrap(),
        kind,
    };
    let kinds = [
        JournalKind::ForkFrom {
            source: ironflowx_proto::ForkSource {
                run_id: ID.parse().unwrap(),
                step: 2,
            },
            function: "charge".into(),
            code: "v2".into(),
            input: None,
            event_id: Some(ID.parse().unwrap()),
            deadline: Some(Timestamp::from_millis(61_000)),
        },
        JournalKind::ForkTo {
            run: ID.parse().unwrap(),
            step: 2,
        },
        JournalKind::Carried {
            position: 1,
            name: "pay".into(),
            once: true,
            input: Some(b"[]".to_vec()),
            output: Some(b"1".to_vec()),
            error: None,
            origin: ID.parse().unwrap(),
        },
    ];
    let good: Vec<_> = kinds.into_iter().map(entry).collect();
    let page = RunJournal {
        entries: good.clone(),
        next: None,
    };
    assert_eq!(
        RunJournal::try_from(wire::GetRunJournalResponse::from(page.clone())),
        Ok(page)
    );
    let wire = |i: usize| wire::JournalEntry::from(good[i].clone());
    for step in [0, 1, 1001, 1002] {
        let mut from = wire(0);
        let Some(Kind::Forked(f)) = &mut from.kind else {
            unreachable!()
        };
        f.from.get_or_insert_default().step = step;
        let mut to = wire(1);
        let Some(Kind::Forked(f)) = &mut to.kind else {
            unreachable!()
        };
        f.step = Some(step);
        for entry in [from, to] {
            assert_eq!(
                JournalEntry::try_from(entry).is_ok(),
                (1..=1001).contains(&step),
                "fork step {step}"
            );
        }
    }
    let mut bad = Vec::new();
    let mut edit = |why, i, f: fn(&mut Kind)| {
        let mut w = wire(i);
        f(w.kind.as_mut().unwrap());
        bad.push((why, w));
    };
    edit("a malformed origin", 2, |k| {
        if let Kind::Carried(f) = k {
            f.origin.clear();
        }
    });
    edit("two carried outcomes", 2, |k| {
        if let Kind::Carried(f) = k {
            f.error.get_or_insert_default().message = "failure".into();
        }
    });
    edit("a carried outcome missing", 2, |k| {
        if let Kind::Carried(f) = k {
            f.output = None;
        }
    });
    edit("a fork with a malformed target ID", 1, |k| {
        if let Kind::Forked(f) = k {
            f.to.get_or_insert_default().run_id.clear();
        }
    });
    edit("a fork without its target step", 1, |k| {
        if let Kind::Forked(f) = k {
            f.step = None;
        }
    });
    edit("a fork with a malformed source ID", 0, |k| {
        if let Kind::Forked(f) = k {
            f.from.get_or_insert_default().run_id.clear();
        }
    });
    edit("a fork whose event ID is malformed", 0, |k| {
        if let Kind::Forked(f) = k {
            f.event_id = Some("bad".into());
        }
    });
    edit("a fork whose event is lost", 0, |k| {
        if let Kind::Forked(f) = k {
            f.event_id = None;
        }
    });
    edit("a fork without a source function", 0, |k| {
        if let Kind::Forked(f) = k {
            f.function = None;
        }
    });
    edit("a fork without a source label", 0, |k| {
        if let Kind::Forked(f) = k {
            f.code = None;
        }
    });
    edit("a source journal entry carrying a deadline", 1, |k| {
        if let Kind::Forked(f) = k {
            f.deadline.get_or_insert_default().seconds = 61;
        }
    });
    edit("a fork whose deadline does not read", 0, |k| {
        if let Kind::Forked(f) = k {
            f.deadline.get_or_insert_default().nanos = 1;
        }
    });
    edit("a source journal entry carrying a creation input", 1, |k| {
        if let Kind::Forked(f) = k {
            f.input = Some("null".into());
        }
    });
    edit("a new fork with a second fork point", 0, |k| {
        if let Kind::Forked(f) = k {
            f.step = Some(77);
        }
    });
    edit("a fork with both sides", 0, |k| {
        if let Kind::Forked(f) = k {
            f.to.get_or_insert_default().run_id = ID.into();
        }
    });
    edit("a fork with neither side", 0, |k| {
        if let Kind::Forked(f) = k {
            f.from = None.into();
        }
    });
    for (why, w) in bad {
        // A page holding it does not decode either.
        let page = wire::GetRunJournalResponse {
            entries: vec![wire(0), w.clone()],
            ..Default::default()
        };
        assert_eq!(RunJournal::try_from(page), Err(Undecodable), "{why}");
        assert_eq!(JournalEntry::try_from(w), Err(Undecodable), "{why}");
    }
}

/// A failed run's fork crosses as the engine offers it (#331, D161): `ForkRun` of this run, failed,
/// a write, its two fields once each and nothing more, from the step its error names, from 1
/// after `ironflowx.too_many_steps`, and else from a step in 1–1,001. Any other does not decode:
/// it could not be acted on.
#[test]
fn a_fork_crosses_only_as_the_engine_offers_it() {
    let at = |ms| Some(Timestamp::from_millis(ms));
    let fork = |from_step: u32| ironflowx_proto::Next {
        operation: "ForkRun".into(),
        request: format!(r#"{{"run_id":"{ID}","from_step":{from_step}}}"#),
        scope: Scope::Write,
        effect: "makes a new run".into(),
    };
    let error = |code: &str, step: Option<u32>| ironflowx_proto::RunError {
        code: Some(code.into()),
        message: "failed".into(),
        step: step.map(|position| ironflowx_proto::StepRef {
            position,
            name: "pay".into(),
        }),
    };
    let failed = ironflowx_proto::Explanation {
        run_id: ID.parse().unwrap(),
        status: ironflowx_proto::RunStatus::Failed,
        reason: "failed".into(),
        code: "v1".into(),
        error: Some(error("declined", Some(2))),
        execution: Some(1),
        ended_at: at(9),
        since: None,
        queued_because: None,
        function_code: None,
        leased_on_label: None,
        due_at: None,
        step: None,
        attempt: None,
        max_attempts: None,
        held_by: None,
        lease_until: None,
        step_deadline: None,
        claimable_at: None,
        lost_leases: None,
        max_lost_leases: None,
        forked_from: None,
        deadline: None,
        next: vec![fork(2)],
    };
    // Which steps each error lets a fork start from, of 0, 1, 2, 3, 1,001 and 1,002.
    let errors = [
        (
            "a step's failure",
            Some(error("declined", Some(2))),
            [false, false, true, false, false, false],
        ),
        (
            "a body failure",
            Some(error("bug", None)),
            [false, true, true, true, true, false],
        ),
        (
            "too many steps",
            Some(error("ironflowx.too_many_steps", None)),
            [false, true, false, false, false, false],
        ),
        // A reason of a later release on a failed run need not carry the error.
        ("no error", None, [false, true, true, true, true, false]),
    ];
    for (why, error, allowed) in errors {
        let reason = if error.is_some() {
            "failed"
        } else {
            "a_reason_from_a_later_release"
        };
        for (from_step, allowed) in [0, 1, 2, 3, 1_001, 1_002].into_iter().zip(allowed) {
            let whole = ironflowx_proto::Explanation {
                reason: reason.into(),
                error: error.clone(),
                next: vec![fork(from_step)],
                ..failed.clone()
            };
            let got =
                ironflowx_proto::Explanation::try_from(wire::Explanation::from(whole.clone()));
            let want = if allowed { Ok(whole) } else { Err(Undecodable) };
            assert_eq!(got, want, "{why}, from step {from_step}");
        }
    }
    type Spoil = fn(&mut wire::Explanation);
    fn request(e: &mut wire::Explanation, request: &str) {
        e.next[0].request = Some(request.replace("ID", ID));
    }
    let changes: [(&str, Spoil); 10] = [
        ("read", |e| e.next[0].scope = "read".into()),
        ("empty", |e| request(e, "{}")),
        ("no step", |e| request(e, r#"{"run_id":"ID"}"#)),
        ("elsewhere", |e| {
            request(
                e,
                r#"{"run_id":"0190b5f0-0000-7000-8000-000000000000","from_step":2}"#,
            )
        }),
        ("with a label", |e| {
            request(e, r#"{"run_id":"ID","from_step":2,"code":"v2"}"#)
        }),
        ("more", |e| {
            request(e, r#"{"run_id":"ID","from_step":2,"x":1}"#)
        }),
        ("step twice", |e| {
            request(e, r#"{"run_id":"ID","from_step":3,"from_step":2}"#)
        }),
        ("wrapped", |e| {
            request(
                e,
                r#"{"$serde_json::private::RawValue":"{\"run_id\":\"ID\",\"from_step\":2}"}"#,
            )
        }),
        ("of a run that waits", |e| {
            e.reason = "waiting_for_claim".into();
            e.status = "queued".into();
            e.since = e.ended_at.clone();
            e.queued_because = Some("created".into());
            e.leased_on_label = Some(0);
        }),
        ("of a reason from a later release on a completed run", |e| {
            e.reason = "a_reason_from_a_later_release".into();
            e.status = "completed".into();
        }),
    ];
    for (why, change) in changes {
        let mut bad = wire::Explanation::from(failed.clone());
        change(&mut bad);
        let got = ironflowx_proto::Explanation::try_from(bad);
        assert_eq!(got, Err(Undecodable), "{why}");
    }
}

/// An explanation crosses whole, every fact set and a reason this client does not know among
/// them; a time, an ID, a status, a maker or a next that does not read spoils it.
#[test]
fn an_explanation_crosses_whole_or_does_not_decode() {
    let at = |ms| Some(Timestamp::from_millis(ms));
    let explained = ironflowx_proto::Explanation {
        run_id: ID.parse().unwrap(),
        status: ironflowx_proto::RunStatus::Running,
        reason: "a_reason_from_a_later_release".into(),
        code: "v1".into(),
        since: at(1),
        queued_because: Some("relabelled".into()),
        function_code: Some("v2".into()),
        leased_on_label: Some(u64::MAX),
        due_at: at(2),
        step: Some(ironflowx_proto::StepRef {
            position: 3,
            name: "pay".into(),
        }),
        attempt: Some(4),
        max_attempts: Some(10),
        error: None,
        execution: Some(5),
        held_by: Some("embedder:app".parse().unwrap()),
        lease_until: at(6),
        step_deadline: at(11),
        claimable_at: at(7),
        lost_leases: Some(8),
        max_lost_leases: Some(10),
        ended_at: at(9),
        forked_from: Some(ironflowx_proto::ForkSource {
            run_id: ID.parse().unwrap(),
            step: 2,
        }),
        deadline: at(10),
        next: vec![
            ironflowx_proto::Next {
                operation: "RelabelRun".into(),
                request: format!(r#" {{"if_unheld": true, "code":"\u00762" ,"run_id":"{ID}"}}"#),
                scope: Scope::Write,
                effect: "moves it".into(),
            },
            ironflowx_proto::Next {
                operation: "AnOperationFromALaterRelease".into(),
                // Keys `serde_json` reads as its own markers in a `Value`, by its features.
                request: r#"{"n":{"$serde_json::private::Number":"x"},"r":{"$serde_json::private::RawValue":"x"}}"#.into(),
                scope: Scope::Read,
                effect: "helps".into(),
            },
        ],
    };
    let sent = wire::Explanation::from(explained.clone());
    assert_eq!(
        ironflowx_proto::Explanation::try_from(sent),
        Ok(explained.clone())
    );
    type Spoil = fn(&mut wire::Explanation);
    fn relabel(e: &mut wire::Explanation, request: String) {
        e.next[0].request = Some(request);
    }
    let changes: [(&str, Spoil); 35] = [
        ("run ID", |e| e.run_id = "x".into()),
        ("status", |e| e.status = "done".into()),
        ("since", |e| e.since.get_or_insert_default().nanos = 1),
        ("due", |e| e.due_at.get_or_insert_default().nanos = 1),
        ("lease", |e| e.lease_until.get_or_insert_default().nanos = 1),
        ("claimable", |e| {
            e.claimable_at.get_or_insert_default().nanos = 1
        }),
        ("end", |e| e.ended_at.get_or_insert_default().nanos = 1),
        ("deadline", |e| e.deadline.get_or_insert_default().nanos = 1),
        ("maker", |e| e.held_by = Some(ID.into())),
        ("no request", |e| e.next[0].request = None),
        ("scope", |e| e.next[0].scope = "everything".into()),
        ("request not JSON", |e| e.next[1].request = Some("{".into())),
        ("request not an object", |e| {
            e.next[1].request = Some("[]".into())
        }),
        ("no reason", |e| e.reason = String::new()),
        ("no label", |e| e.code = String::new()),
        ("no operation", |e| e.next[0].operation = String::new()),
        ("fork source", |e| {
            e.forked_from.get_or_insert_default().run_id = "x".into()
        }),
        ("no effect", |e| e.next[1].effect = String::new()),
        ("relabel read", |e| e.next[0].scope = "read".into()),
        ("relabel empty", |e| e.next[0].request = Some("{}".into())),
        ("relabel unguarded", |e| {
            relabel(e, format!(r#"{{"run_id":"{ID}","code":"v2"}}"#))
        }),
        ("relabel guard off", |e| {
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"v2","if_unheld":false}}"#),
            )
        }),
        ("relabel elsewhere", |e| {
            relabel(
                e,
                r#"{"run_id":"0190b5f0-0000-7000-8000-000000000000","code":"v2","if_unheld":true}"#
                    .into(),
            )
        }),
        ("relabel to another label", |e| {
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"v1","if_unheld":true}}"#),
            )
        }),
        ("relabel guard twice", |e| {
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"v2","if_unheld":false,"if_unheld":true}}"#),
            )
        }),
        ("relabel more", |e| {
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"v2","if_unheld":true,"x":1}}"#),
            )
        }),
        ("relabel to its own label", |e| {
            e.function_code = Some("v1".into());
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"v1","if_unheld":true}}"#),
            )
        }),
        ("relabel to no label", |e| {
            e.function_code = Some(String::new());
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"","if_unheld":true}}"#),
            )
        }),
        ("relabel to a label outside the rules", |e| {
            e.function_code = Some("v 2".into());
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"v 2","if_unheld":true}}"#),
            )
        }),
        ("relabel to a label too long", |e| {
            let long = "v".repeat(129);
            e.function_code = Some(long.clone());
            relabel(
                e,
                format!(r#"{{"run_id":"{ID}","code":"{long}","if_unheld":true}}"#),
            );
        }),
        ("relabel wrapped", |e| {
            relabel(
                e,
                format!(
                    r#"{{"$serde_json::private::RawValue":"{{\"run_id\":\"{ID}\",\"code\":\"v2\",\"if_unheld\":true}}"}}"#
                ),
            );
        }),
        ("empty function label, nothing offered", |e| {
            e.function_code = Some(String::new());
            e.next.remove(0);
        }),
        ("relabel of a completed run", |e| {
            e.status = "completed".into()
        }),
        ("relabel of a failed run", |e| e.status = "failed".into()),
        ("second next", |e| {
            let mut bad = e.next[0].clone();
            bad.request = None;
            e.next.push(bad);
        }),
    ];
    for (why, change) in changes {
        let mut bad = wire::Explanation::from(explained.clone());
        change(&mut bad);
        let got = ironflowx_proto::Explanation::try_from(bad);
        assert_eq!(got, Err(Undecodable), "{why}");
    }
    // A run on its function's label names none, and is offered nothing.
    let on_its_label = ironflowx_proto::Explanation {
        function_code: None,
        next: explained.next[1..].to_vec(),
        ..explained.clone()
    };
    let sent = wire::Explanation::from(on_its_label.clone());
    assert_eq!(
        ironflowx_proto::Explanation::try_from(sent),
        Ok(on_its_label)
    );
    // The longest label a put takes is one a relabel may move to.
    let longest = ironflowx_proto::Explanation {
        function_code: Some("v".repeat(128)),
        next: vec![ironflowx_proto::Next {
            request: format!(
                r#"{{"run_id":"{ID}","code":"{}","if_unheld":true}}"#,
                "v".repeat(128)
            ),
            ..explained.next[0].clone()
        }],
        ..explained.clone()
    };
    let sent = wire::Explanation::from(longest.clone());
    assert_eq!(ironflowx_proto::Explanation::try_from(sent), Ok(longest));
    // A reason of this release decodes with its facts, and not without any one of them.
    let facts: [(&str, &[(&str, Spoil)]); 7] = [
        (
            "waiting_for_claim",
            &[
                ("since", |e| e.since = None.into()),
                ("queued because", |e| e.queued_because = None),
                ("a queued because", |e| {
                    e.queued_because = Some(String::new())
                }),
                ("leased on label", |e| e.leased_on_label = None),
            ],
        ),
        (
            "retry_delay",
            &[
                ("due", |e| e.due_at = None.into()),
                ("attempt", |e| e.attempt = None),
                ("most attempts", |e| e.max_attempts = None),
                ("error", |e| e.error = None.into()),
            ],
        ),
        (
            "sleeping",
            &[
                ("due", |e| e.due_at = None.into()),
                ("step", |e| e.step = None.into()),
            ],
        ),
        (
            "leased",
            &[
                ("execution", |e| e.execution = None),
                ("holder", |e| e.held_by = None),
                ("lease", |e| e.lease_until = None.into()),
            ],
        ),
        (
            "lease_lapsed",
            &[
                ("lease", |e| e.lease_until = None.into()),
                ("claimable", |e| e.claimable_at = None.into()),
                ("lost leases", |e| e.lost_leases = None),
                ("most lost leases", |e| e.max_lost_leases = None),
                ("leased on label", |e| e.leased_on_label = None),
            ],
        ),
        (
            "completed",
            &[
                ("end", |e| e.ended_at = None.into()),
                ("execution", |e| e.execution = None),
            ],
        ),
        (
            "failed",
            &[
                ("end", |e| e.ended_at = None.into()),
                ("error", |e| e.error = None.into()),
                ("execution", |e| e.execution = None),
            ],
        ),
    ];
    let with_error = ironflowx_proto::Explanation {
        error: Some(ironflowx_proto::RunError {
            code: Some("card_declined".into()),
            message: "declined".into(),
            step: None,
        }),
        ..explained.clone()
    };
    for (reason, drops) in facts {
        use ironflowx_proto::RunStatus::{Completed, Failed, Queued, Running};
        let status = match reason {
            "waiting_for_claim" | "retry_delay" | "sleeping" => Queued,
            "leased" | "lease_lapsed" => Running,
            "completed" => Completed,
            _ => Failed,
        };
        // A relabel is offered only to a run a claim would take on its function's label.
        let offers_relabel = matches!(reason, "waiting_for_claim" | "lease_lapsed");
        let mut whole = ironflowx_proto::Explanation {
            reason: reason.into(),
            status,
            ..with_error.clone()
        };
        if !offers_relabel {
            let got =
                ironflowx_proto::Explanation::try_from(wire::Explanation::from(whole.clone()));
            assert_eq!(got, Err(Undecodable), "{reason} offering a relabel");
            whole.next.remove(0);
        }
        let sent = wire::Explanation::from(whole.clone());
        assert_eq!(
            ironflowx_proto::Explanation::try_from(sent),
            Ok(whole.clone()),
            "{reason}"
        );
        for (fact, drop) in drops {
            let mut bad = wire::Explanation::from(whole.clone());
            drop(&mut bad);
            let got = ironflowx_proto::Explanation::try_from(bad);
            assert_eq!(got, Err(Undecodable), "{reason} without its {fact}");
        }
        // On a status it does not explain.
        let mut bad = wire::Explanation::from(whole.clone());
        bad.status = if status == Queued {
            "running"
        } else {
            "queued"
        }
        .into();
        let got = ironflowx_proto::Explanation::try_from(bad);
        assert_eq!(got, Err(Undecodable), "{reason} on another status");
    }
}

/// A sleep crosses whole: the request's seconds or time, the answer's due time, which it must
/// have, and a journal's `step_began` with when the sleep is due.
#[test]
fn a_sleep_crosses_whole() {
    use ironflowx_proto::{BeginStepRequest, BeginStepResponse, JournalEntry, JournalKind};
    let begin = BeginStepRequest {
        lease: "0190b5f0-0000-7000-8000-000000000001.1".into(),
        position: 2,
        name: "nap".into(),
        sleep_seconds: Some(3600),
        sleep_until: None,
        timeout_seconds: None,
        ..BeginStepRequest::default()
    };
    let sent = wire::BeginStepRequest::try_from(begin.clone()).unwrap();
    assert_eq!(
        sent.sleep,
        Some(wire::begin_step_request::Sleep::SleepSeconds(3600))
    );
    assert_eq!(BeginStepRequest::try_from(sent), Ok(begin.clone()));
    // Or until a time, in the same oneof.
    let until = Timestamp::from_millis(1_800_003_600_007);
    let begin = BeginStepRequest {
        sleep_seconds: None,
        sleep_until: Some(until),
        timeout_seconds: None,
        ..begin
    };
    let sent = wire::BeginStepRequest::try_from(begin.clone()).unwrap();
    let Some(wire::begin_step_request::Sleep::SleepUntil(time)) = &sent.sleep else {
        panic!("{:?}", sent.sleep);
    };
    assert_eq!((time.seconds, time.nanos), (1_800_003_600, 7_000_000));
    assert_eq!(BeginStepRequest::try_from(sent.clone()), Ok(begin.clone()));
    // A time finer than a millisecond is no time; the wire holds one sleep, so both are refused
    // as the engine refuses them; and a time the wire cannot hold is not clamped to one it can.
    let no_time = OpError {
        kind: ErrorKind::Invalid,
        message: "a time is in whole milliseconds and in years 0001 to 9999".into(),
        hint: None,
        reason: None,
    };
    let mut finer = sent;
    if let Some(wire::begin_step_request::Sleep::SleepUntil(time)) = finer.sleep.as_mut() {
        time.nanos += 1;
    }
    assert_eq!(BeginStepRequest::try_from(finer), Err(no_time.clone()));
    let both = BeginStepRequest {
        sleep_seconds: Some(60),
        ..begin.clone()
    };
    let refused = wire::BeginStepRequest::try_from(both).unwrap_err();
    assert_eq!(
        (
            refused.kind,
            refused.reason.as_deref(),
            refused.message.as_str()
        ),
        (
            ErrorKind::Invalid,
            Some("sleep_out_of_range"),
            "a sleep is sleep_seconds or sleep_until, not both"
        )
    );
    let past = BeginStepRequest {
        sleep_until: Some(Timestamp::from_millis(i64::MAX)),
        timeout_seconds: None,
        ..begin
    };
    assert_eq!(wire::BeginStepRequest::try_from(past), Err(no_time));
    let sleeping = BeginStepResponse::Sleeping {
        due_at: Timestamp::from_millis(1_800_003_600_000),
    };
    let mut wire = wire::BeginStepResponse::from(sleeping.clone());
    assert_eq!(BeginStepResponse::try_from(wire.clone()), Ok(sleeping));
    if let Some(wire::begin_step_response::Answer::Sleeping(s)) = wire.answer.as_mut() {
        s.due_at = None.into();
    }
    assert_eq!(BeginStepResponse::try_from(wire), Err(Undecodable));
    let began = JournalEntry {
        number: 3,
        at: Timestamp::from_millis(1_800_000_000_000),
        by: "embedder:app".parse().unwrap(),
        kind: JournalKind::StepBegan {
            execution: 1,
            position: 2,
            name: "nap".into(),
            once: false,
            input: None,
            sleep_until: Some(Timestamp::from_millis(1_800_003_600_000)),
            deadline: None,
        },
    };
    let mut crossed = wire::JournalEntry::from(began.clone());
    assert_eq!(JournalEntry::try_from(crossed.clone()), Ok(began));
    // A due time finer than a millisecond is no time: the entry does not decode.
    if let Some(wire::journal_entry::Kind::StepBegan(b)) = crossed.kind.as_mut() {
        b.sleep_until.as_option_mut().unwrap().nanos = 1;
    }
    assert_eq!(JournalEntry::try_from(crossed), Err(Undecodable));
}

/// A step's deadline finer than a millisecond is no time, in each message that carries one: the
/// message does not decode, rather than drop the deadline (STD-17, review round 4).
#[test]
fn a_step_deadline_finer_than_a_millisecond_does_not_decode() {
    use ironflowx_proto::{BeginStepResponse, Explanation, JournalEntry, JournalKind, Run};
    let mut begun = wire::BeginStepResponse::from(BeginStepResponse::Run {
        attempt: 1,
        timeout_at: None,
    });
    let Some(wire::begin_step_response::Answer::Run(r)) = begun.answer.as_mut() else {
        panic!("a run");
    };
    r.timeout_at.get_or_insert_default().nanos = 1;
    assert_eq!(
        BeginStepResponse::try_from(begun),
        Err(Undecodable),
        "begin"
    );

    let mut entry = wire::JournalEntry::from(JournalEntry {
        number: 1,
        at: Timestamp::from_millis(0),
        by: "embedder:app".parse().unwrap(),
        kind: JournalKind::StepBegan {
            execution: 1,
            position: 1,
            name: "pay".into(),
            once: false,
            input: None,
            sleep_until: None,
            deadline: None,
        },
    });
    let Some(wire::journal_entry::Kind::StepBegan(b)) = entry.kind.as_mut() else {
        panic!("a begin");
    };
    b.deadline.get_or_insert_default().nanos = 1;
    assert_eq!(JournalEntry::try_from(entry), Err(Undecodable), "journal");

    let mut run = wire::Run {
        run_id: ID.into(),
        status: "running".into(),
        input: Some("null".into()),
        created_by: "embedder:app".into(),
        step: Some("pay".into()),
        ..Default::default()
    };
    run.created_at.get_or_insert_default();
    assert!(Run::try_from(run.clone()).is_ok(), "the run without it");
    run.step_deadline.get_or_insert_default().nanos = 1;
    assert_eq!(Run::try_from(run), Err(Undecodable), "run");

    let mut explained = wire::Explanation {
        run_id: ID.into(),
        status: "running".into(),
        code: "v1".into(),
        reason: "leased".into(),
        execution: Some(1),
        held_by: Some("embedder:app".into()),
        ..Default::default()
    };
    explained.lease_until.get_or_insert_default();
    assert!(
        Explanation::try_from(explained.clone()).is_ok(),
        "the explanation without it"
    );
    explained.step_deadline.get_or_insert_default().nanos = 1;
    assert_eq!(
        Explanation::try_from(explained),
        Err(Undecodable),
        "explanation"
    );
}
