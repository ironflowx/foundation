//! Independent protobuf expectations for the recording adapter's run replies.

use crate::common::{DATA, KEY, METADATA};
use ironflowx_proto::wire;

const RUN: &str = "0190b5f0-0000-7000-8000-000000000006";
const EVENT: &str = "0190b5f0-0000-7000-8000-000000000005";

macro_rules! times {
    ($message:expr; $($field:ident = $ms:literal),+ $(,)?) => {{
        let mut message = $message;
        $(
            let timestamp = message.$field.get_or_insert_default();
            timestamp.seconds = 1_700_000_000;
            timestamp.nanos = $ms * 1_000_000;
        )+
        message
    }};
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
        ..function()
    };
    wire::ListFunctionsResponse {
        functions: vec![function(), bare],
        next: Some("0123456789abcdef0123456789abcdef.refund".into()),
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
        position: u32::MAX,
        name: "réserve\u{1}".into(),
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
        ..Default::default()
    }; created_at = 3, due_at = 4, lease_until = 5, ended_at = 6)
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
