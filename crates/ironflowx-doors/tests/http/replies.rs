//! Independent protobuf expectations for the recording adapter's replies.

use crate::common::{CREATED, DATA, KEY, METADATA, RELABEL};
use ironflowx_proto::wire;

const RUN: &str = "0190b5f0-0000-7000-8000-000000000006";
const EVENT: &str = "0190b5f0-0000-7000-8000-000000000005";

/// Sets each field to `$ms` past the second `$seconds`, 1,700,000,000 unless named.
macro_rules! times {
    ($message:expr; $($field:ident = $ms:literal),+ $(,)?) => {
        times!($message; 1_700_000_000 s; $($field = $ms),+)
    };
    ($message:expr; $seconds:literal s; $($field:ident = $ms:literal),+ $(,)?) => {{
        let mut message = $message;
        $(
            let timestamp = message.$field.get_or_insert_default();
            timestamp.seconds = $seconds;
            timestamp.nanos = $ms * 1_000_000;
        )+
        message
    }};
}

pub fn whoami() -> wire::WhoamiResponse {
    times!(wire::WhoamiResponse {
        key_id: Some(KEY[4..40].into()),
        scopes: vec!["read".into(), "admin".into()],
        environment: "default/main".into(),
        ..Default::default()
    }; 1_800_000_000 s; expires_at = 123)
}

pub fn environments() -> wire::ListEnvironmentsResponse {
    let main = times!(wire::Environment {
        env: "0190b5f0-0000-7000-8000-000000000003.00112233445566778899aabbccddeeff".into(),
        name: "main".into(),
        address: "default/main".into(),
        project_id: "0190b5f0-0000-7000-8000-000000000004".into(),
        ..Default::default()
    }; created_at = 9);
    wire::ListEnvironmentsResponse {
        environments: vec![main],
        ..Default::default()
    }
}

fn created_info() -> wire::KeyInfo {
    let info = times!(wire::KeyInfo {
        key_id: CREATED[4..40].into(),
        label: Some("agent é".into()),
        scopes: vec!["read".into(), "write".into()],
        origin: "created".into(),
        created_by: Some(KEY[4..40].into()),
        status: "active".into(),
        ..Default::default()
    }; created_at = 1);
    times!(info; 1_800_000_000 s; expires_at = 120)
}

pub fn created() -> wire::CreateKeyResponse {
    wire::CreateKeyResponse {
        key: CREATED.into(),
        info: Some(created_info()).into(),
        ..Default::default()
    }
}

pub fn keys() -> wire::ListKeysResponse {
    let bootstrap = times!(wire::KeyInfo {
        key_id: KEY[4..40].into(),
        scopes: vec!["admin".into()],
        origin: "minted".into(),
        status: "revoked".into(),
        ..Default::default()
    }; 0 s; created_at = 0);
    wire::ListKeysResponse {
        keys: vec![created_info(), bootstrap],
        next: Some("0123.7".into()),
        ..Default::default()
    }
}

pub fn emitted(duplicate: bool) -> wire::EmitResponse {
    wire::EmitResponse {
        event_id: EVENT.into(),
        duplicate,
        ..Default::default()
    }
}

/// Each error kind's name, as `common::KINDS` lists them.
pub const KINDS: [&str; 9] = [
    "invalid",
    "unauthenticated",
    "permission_denied",
    "not_found",
    "unknown",
    "resource_exhausted",
    "unavailable",
    "internal",
    "conflict",
];

/// A new event, a duplicate, then each kind of error with a reason and no hint, with an empty
/// hint, and with a hint.
pub fn batch() -> wire::EmitBatchResponse {
    let item = |result| wire::EmitBatchItem {
        result: Some(result),
        ..Default::default()
    };
    let mut items = vec![item(emitted(false).into()), item(emitted(true).into())];
    for kind in KINDS {
        for hint in [None, Some(""), Some("do\nthis")] {
            let error = wire::ErrorInfo {
                kind: kind.into(),
                message: "réfusé % \"x\"".into(),
                hint: hint.map(Into::into),
                reason: hint.is_none().then(|| "future_code".into()),
                ..Default::default()
            };
            items.push(item(error.into()));
        }
    }
    wire::EmitBatchResponse {
        items,
        ..Default::default()
    }
}

pub fn function() -> wire::Function {
    times!(wire::Function {
        name: "charge".into(),
        code: "v1.2_b-3".into(),
        triggers: vec!["commande.passée".into(), "order.paid".into()],
        max_attempts: Some(u32::MAX),
        first_delay_seconds: Some(3),
        max_delay_seconds: Some(91),
        put_by: "embedder:a b".into(),
        run_timeout_seconds: Some(31_622_400),
        step_timeout_seconds: Some(86_400),
        ..Default::default()
    }; put_at = 2)
}

pub fn put() -> wire::PutFunctionResponse {
    wire::PutFunctionResponse {
        function: Some(function()).into(),
        changed: true,
        ..Default::default()
    }
}

pub fn functions() -> wire::ListFunctionsResponse {
    let bare = wire::Function {
        name: "refund".into(),
        triggers: Vec::new(),
        max_attempts: None,
        first_delay_seconds: None,
        max_delay_seconds: None,
        run_timeout_seconds: None,
        step_timeout_seconds: None,
        ..function()
    };
    wire::ListFunctionsResponse {
        functions: vec![function(), bare],
        next: Some("0123456789abcdef0123456789abcdef.refund".into()),
        ..Default::default()
    }
}

pub fn explained() -> wire::Explanation {
    times!(wire::Explanation {
        run_id: RUN.into(),
        status: "running".into(),
        reason: "a_reason_from_a_later_release".into(),
        code: "v2-hotfix".into(),
        queued_because: Some("relabelled".into()),
        function_code: Some("v3".into()),
        leased_on_label: Some(u64::MAX),
        step: Some(step()).into(),
        attempt: Some(u32::MAX - 4),
        max_attempts: Some(100),
        error: Some(error(true)).into(),
        execution: Some(u32::MAX),
        held_by: Some("embedder:app".into()),
        lost_leases: Some(9),
        max_lost_leases: Some(10),
        forked_from: Some(wire::ForkSource {
            run_id: RUN.into(),
            step: 1000,
            ..Default::default()
        })
        .into(),
        next: vec![
            wire::Next {
                operation: "RelabelRun".into(),
                request: Some(RELABEL.into()),
                scope: "write".into(),
                effect: "moves the run\u{1} ✗".into(),
                ..Default::default()
            },
            wire::Next {
                operation: "AnOperationFromALaterRelease".into(),
                request: Some(METADATA.into()),
                scope: "read".into(),
                effect: "\u{2028}".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    }; since = 11, due_at = 12, lease_until = 13, claimable_at = 14, ended_at = 15, step_deadline = 16,
    deadline = 17)
}

pub fn relabelled() -> wire::RelabelRunResponse {
    wire::RelabelRunResponse {
        run: Some(run(false)).into(),
        changed: true,
        ..Default::default()
    }
}

pub fn started() -> wire::StartRunResponse {
    wire::StartRunResponse {
        run_id: RUN.into(),
        duplicate: true,
        ..Default::default()
    }
}

fn step() -> wire::StepRef {
    wire::StepRef {
        position: u32::MAX - 3,
        name: "débite\u{2}".into(),
        ..Default::default()
    }
}

fn error(coded: bool) -> wire::RunError {
    wire::RunError {
        code: coded.then(|| "ironflowx.step_order".into()),
        message: "lost\u{1} ✗".into(),
        step: Some(step()).into(),
        ..Default::default()
    }
}

pub fn run(triggered: bool) -> wire::Run {
    times!(wire::Run {
        run_id: RUN.into(),
        function: "charge".into(),
        code: "v1".into(),
        status: "completed".into(),
        input: (!triggered).then(|| DATA.into()),
        output: Some(METADATA.into()),
        event_id: triggered.then(|| EVENT.into()),
        created_by: format!("key:{}", &KEY[4..40]),
        execution: u32::MAX,
        steps: 1_000,
        step: Some("réserve\u{1}".into()),
        lost_leases: u32::MAX - 1,
        body_failures: 2,
        error: Some(error(!triggered)).into(),
        journal_length: u32::MAX - 2,
        ..Default::default()
    }; created_at = 3, due_at = 4, lease_until = 5, ended_at = 6, deadline = 7, step_deadline = 17)
}

/// A journal page's next cursor: an incarnation token, a run and the page's last number.
pub const JOURNAL_NEXT: &str =
    "0123456789abcdef0123456789abcdef.0190b5f0-0000-7000-8000-000000000001.7";

pub fn journal() -> wire::GetRunJournalResponse {
    use wire::journal_entry::Kind;
    let key = format!("key:{}", &KEY[4..40]);
    let kinds: Vec<Kind> = vec![
        times!(wire::JournalCreated {
            function: "charge".into(),
            code: "v1".into(),
            input: Some(DATA.into()),
            ..Default::default()
        }; deadline = 1)
        .into(),
        wire::JournalCreated {
            function: "charge".into(),
            code: "v2".into(),
            event_id: Some(EVENT.into()),
            ..Default::default()
        }
        .into(),
        times!(wire::JournalClaimed {
            execution: u32::MAX,
            ..Default::default()
        }; lease_until = 3)
        .into(),
        times!(wire::JournalClaimed {
            execution: 2,
            lost_lease: true,
            lost_leases: Some(u32::MAX - 1),
            ..Default::default()
        }; lease_until = 4)
        .into(),
        times!(wire::JournalReleased {
            execution: 3,
            ..Default::default()
        }; due_at = 5)
        .into(),
        times!(wire::JournalStepBegan {
            execution: 4,
            position: u32::MAX - 3,
            name: "réserve\u{1}".into(),
            once: true,
            input: Some(METADATA.into()),
            ..Default::default()
        }; deadline = 90)
        .into(),
        wire::JournalStepBegan {
            execution: 5,
            position: 1,
            name: "pay".into(),
            ..Default::default()
        }
        .into(),
        wire::JournalStepCompleted {
            execution: 6,
            position: 2,
            output: Some(DATA.into()),
            ..Default::default()
        }
        .into(),
        times!(wire::JournalStepFailed {
            execution: 7,
            position: 3,
            error: Some(error(true)).into(),
            attempt: u32::MAX - 2,
            ..Default::default()
        }; due_at = 6)
        .into(),
        wire::JournalStepFailed {
            execution: 8,
            position: 4,
            error: Some(error(false)).into(),
            attempt: 1,
            r#final: true,
            ..Default::default()
        }
        .into(),
        times!(wire::JournalBodyFailed {
            execution: 9,
            error: Some(wire::RunError {
                step: None.into(),
                ..error(true)
            }).into(),
            attempt: 2,
            ..Default::default()
        }; due_at = 7)
        .into(),
        wire::JournalCompleted {
            execution: 10,
            output: Some(METADATA.into()),
            ..Default::default()
        }
        .into(),
        wire::JournalFailed {
            execution: 11,
            error: Some(error(true)).into(),
            lost_leases: Some(10),
            body_failures: Some(0),
            ..Default::default()
        }
        .into(),
        wire::JournalFailed {
            execution: 12,
            error: Some(error(true)).into(),
            body_failures: Some(u32::MAX),
            ..Default::default()
        }
        .into(),
        wire::JournalRelabelled {
            from: "v1".into(),
            to: "v2-hotfix".into(),
            execution: Some(u32::MAX),
            ..Default::default()
        }
        .into(),
        wire::JournalRelabelled {
            from: "v2-hotfix".into(),
            to: "v3".into(),
            ..Default::default()
        }
        .into(),
    ];
    let entries = kinds.into_iter().zip(1..).map(|(kind, n)| {
        let mut entry = wire::JournalEntry {
            number: if n == 14 { u32::MAX } else { n },
            by: if n % 2 == 0 {
                "embedder:app".into()
            } else {
                key.clone()
            },
            kind: Some(kind),
            ..Default::default()
        };
        let at = entry.at.get_or_insert_default();
        at.seconds = 1_700_000_000;
        at.nanos = i32::try_from(n * 10).unwrap() * 1_000_000;
        entry
    });
    wire::GetRunJournalResponse {
        entries: entries.collect(),
        next: Some(JOURNAL_NEXT.into()),
        ..Default::default()
    }
}

pub fn runs() -> wire::ListRunsResponse {
    let started = times!(wire::RunSummary {
        run_id: RUN.into(),
        function: "charge".into(),
        code: "v1".into(),
        status: "failed".into(),
        created_by: format!("key:{}", &KEY[4..40]),
        execution: u32::MAX,
        steps: 1_000,
        step: Some("réserve\u{1}".into()),
        lost_leases: u32::MAX - 1,
        body_failures: u32::MAX - 2,
        error: Some(wire::ListedError {
            code: Some("ironflowx.step_order".into()),
            step: Some(step()).into(),
            ..Default::default()
        }).into(),
        ..Default::default()
    }; created_at = 3, due_at = 4, lease_until = 5, ended_at = 6);
    let triggered = times!(wire::RunSummary {
        run_id: RUN.into(),
        function: "charge".into(),
        code: "v1".into(),
        status: "queued".into(),
        event_id: Some(EVENT.into()),
        created_by: "embedder:app".into(),
        error: Some(wire::ListedError::default()).into(),
        body_failures: 1,
        ..Default::default()
    }; created_at = 3);
    let clean = wire::RunSummary {
        error: None.into(),
        body_failures: 0,
        ..triggered.clone()
    };
    wire::ListRunsResponse {
        runs: vec![started, triggered, clean],
        next: Some("0123456789abcdef0123456789abcdef.7".into()),
        ..Default::default()
    }
}

pub fn event() -> wire::Event {
    times!(wire::Event {
        event_id: EVENT.into(),
        name: "commande.passée".into(),
        data: Some(DATA.into()),
        metadata: Some(METADATA.into()),
        version: i64::MAX,
        idempotency_key: Some("clé\u{1}".into()),
        emitted_by: format!("key:{}", &KEY[4..40]),
        ..Default::default()
    }; time = 120)
}

pub fn events() -> wire::ListEventsResponse {
    let plain = wire::Event {
        data: Some("null".into()),
        metadata: None,
        version: 1,
        idempotency_key: None,
        emitted_by: "embedder:a b".into(),
        ..event()
    };
    wire::ListEventsResponse {
        events: vec![event(), plain],
        next: Some("0123.7".into()),
        ..Default::default()
    }
}

pub fn claim(triggered: bool) -> wire::ClaimRunResponse {
    let claim = times!(wire::Claim {
        run_id: RUN.into(),
        lease: format!("{RUN}.7"),
        function: "charge".into(),
        code: "v1".into(),
        execution: 7,
        input: (!triggered).then(|| DATA.into()),
        renew_after_seconds: 20,
        event: triggered.then(event).into(),
        ..Default::default()
    }; lease_until = 7);
    wire::ClaimRunResponse {
        claim: Some(claim).into(),
        ..Default::default()
    }
}

pub fn begun() -> wire::BeginStepResponse {
    wire::BeginStepResponse {
        answer: Some(
            wire::StepCompleted {
                output: Some(DATA.into()),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    }
}

pub fn step_output() -> wire::CompleteStepResponse {
    wire::CompleteStepResponse {
        answer: Some(
            wire::StepCompleted {
                output: Some(METADATA.into()),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    }
}

pub fn step_failure() -> wire::FailStepResponse {
    wire::FailStepResponse {
        answer: Some(
            wire::StepFailed {
                error: Some(error(true)).into(),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    }
}

pub fn run_end() -> wire::CompleteRunResponse {
    wire::CompleteRunResponse {
        ended: Some(wire::Ended {
            run: Some(wire::RunEnd {
                run_id: RUN.into(),
                status: "failed".into(),
                error: Some(error(true)).into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

pub fn run_failure() -> wire::FailRunResponse {
    wire::FailRunResponse {
        answer: Some(times!(wire::Retry::default(); due_at = 8).into()),
        ..Default::default()
    }
}

pub fn renewed() -> wire::HeartbeatResponse {
    wire::HeartbeatResponse {
        results: vec![
            wire::HeartbeatResult {
                result: Some(times!(wire::Renewed::default(); lease_until = 7).into()),
                ..Default::default()
            },
            wire::HeartbeatResult {
                result: Some(
                    wire::ErrorInfo {
                        kind: "conflict".into(),
                        message: "the execution is over".into(),
                        hint: Some("this execution is over".into()),
                        ..Default::default()
                    }
                    .into(),
                ),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

pub fn released() -> wire::ReleaseRunResponse {
    times!(wire::ReleaseRunResponse::default(); due_at = 8)
}
