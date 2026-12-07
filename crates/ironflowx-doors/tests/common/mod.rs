//! A door in front of a recording `Operations`.

use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use ironflowx_core::{
    Address, ErrorKind, KeyId, KeyOrigin, Lease, RunId, Scope, Secret, Timestamp,
};
use ironflowx_doors::{Readiness, Slot, WaitingOn, router};
use ironflowx_proto::*;
use tokio::net::TcpListener;

pub const KEY: &str =
    "ixk_0190b5f0-0000-7000-8000-000000000001_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

pub fn whoami() -> Whoami {
    Whoami {
        key_id: Some(KEY[4..40].parse().unwrap()),
        scopes: [Scope::Read, Scope::Admin].into(),
        environment: Address::new("default", "main"),
        expires_at: Some(Timestamp::from_millis(1_800_000_000_123)),
    }
}

/// Each kind once, in no order that matters.
pub const KINDS: [ErrorKind; 9] = [
    ErrorKind::Invalid,
    ErrorKind::Unauthenticated,
    ErrorKind::PermissionDenied,
    ErrorKind::NotFound,
    ErrorKind::Unknown,
    ErrorKind::ResourceExhausted,
    ErrorKind::Unavailable,
    ErrorKind::Internal,
    ErrorKind::Conflict,
];

const EVENT_ID: &str = "0190b5f0-0000-7000-8000-000000000005";

pub fn emitted() -> EmitResponse {
    EmitResponse {
        event_id: EVENT_ID.parse().unwrap(),
        duplicate: false,
    }
}

/// What a batch of any items answers: a new event, a duplicate, and each kind of error, with a hint
/// and without, and with an additional reason when the hint is absent.
pub fn batch() -> EmitBatchResponse {
    let duplicate = EmitResponse {
        duplicate: true,
        ..emitted()
    };
    let mut items = vec![Ok(emitted()), Ok(duplicate)];
    for kind in KINDS {
        for hint in [None, Some(String::new()), Some("do\nthis".to_owned())] {
            items.push(Err(OpError {
                reason: hint.is_none().then(|| "future_code".into()),
                kind,
                message: "réfusé % \"x\"".into(),
                hint,
            }));
        }
    }
    EmitBatchResponse { items }
}

/// Data and metadata that any JSON encoder but a copy would change.
pub const DATA: &str =
    "\t{ \"b\": 1.50,\r\n \"a\": [9007199254740993, \"\\u00e9é\\\\\\\"\", 1e2] } ";
/// The relabel the engine offers [`explained`]'s run, as no encoder but a copy would write it.
pub const RELABEL: &str =
    " {\"if_unheld\" :true,\"code\":\"v3\", \"run_id\":\"0190b5f0-0000-7000-8000-000000000006\"}";
pub const METADATA: &str = "{\"z\":\"\u{7f}\u{2028}😀\\ud83d\\ude00\\/\" , \"a\":-0}";

pub fn event() -> Event {
    Event {
        content_type: None,
        event_id: EVENT_ID.parse().unwrap(),
        name: "commande.passée".into(),
        data: DATA.into(),
        metadata: Some(METADATA.into()),
        version: i64::MAX,
        idempotency_key: Some("clé\u{1}".into()),
        time: Timestamp::from_millis(1_700_000_000_120),
        emitted_by: format!("key:{}", &KEY[4..40]).parse().unwrap(),
    }
}

pub fn event_page() -> EventPage {
    let plain = Event {
        data: "null".into(),
        metadata: None,
        version: 1,
        idempotency_key: None,
        emitted_by: "embedder:a b".parse().unwrap(),
        ..event()
    };
    EventPage {
        events: vec![event(), plain],
        next: Some("0123.7".into()),
    }
}

/// The key a `create_key` answers.
pub const CREATED: &str =
    "ixk_0190b5f0-0000-7000-8000-000000000002_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";

pub fn environments() -> Vec<Environment> {
    vec![Environment {
        env: "0190b5f0-0000-7000-8000-000000000003.00112233445566778899aabbccddeeff"
            .parse()
            .unwrap(),
        name: "main".into(),
        address: Address::new("default", "main"),
        project_id: "0190b5f0-0000-7000-8000-000000000004".parse().unwrap(),
        created_at: Timestamp::from_millis(1_700_000_000_009),
    }]
}

pub fn created() -> CreatedKey {
    CreatedKey {
        key: Secret::new(CREATED.to_owned()),
        info: KeyInfo {
            key_id: CREATED[4..40].parse().unwrap(),
            label: Some("agent é".into()),
            scopes: [Scope::Read, Scope::Write].into(),
            origin: KeyOrigin::Created,
            created_by: Some(KEY[4..40].parse::<KeyId>().unwrap().into()),
            created_at: Timestamp::from_millis(1_700_000_000_001),
            expires_at: Some(Timestamp::from_millis(1_800_000_000_120)),
            status: KeyStatus::Active,
        },
    }
}

pub fn key_page() -> KeyPage {
    let bootstrap = KeyInfo {
        key_id: KEY[4..40].parse().unwrap(),
        label: None,
        scopes: [Scope::Admin].into(),
        origin: KeyOrigin::Minted,
        created_by: None,
        created_at: Timestamp::from_millis(0),
        expires_at: None,
        status: KeyStatus::Revoked,
    };
    KeyPage {
        keys: vec![created().info, bootstrap],
        next: Some("0123.7".into()),
    }
}

const RUN_ID: &str = "0190b5f0-0000-7000-8000-000000000006";

fn run_id() -> RunId {
    RUN_ID.parse().unwrap()
}

pub fn function() -> Function {
    Function {
        name: "charge".into(),
        code: "v1.2_b-3".into(),
        triggers: vec!["commande.passée".into(), "order.paid".into()],
        max_attempts: Some(u32::MAX),
        first_delay_seconds: Some(3),
        max_delay_seconds: Some(91),
        put_at: Timestamp::from_millis(1_700_000_000_002),
        put_by: "embedder:a b".parse().unwrap(),
        run_timeout_seconds: Some(31_622_400),
        step_timeout_seconds: Some(86_400),
    }
}

/// A page of two functions, one with every policy field absent, and a cursor.
pub fn function_page() -> FunctionPage {
    let bare = Function {
        name: "refund".into(),
        triggers: Vec::new(),
        max_attempts: None,
        first_delay_seconds: None,
        max_delay_seconds: None,
        run_timeout_seconds: None,
        step_timeout_seconds: None,
        ..function()
    };
    FunctionPage {
        functions: vec![function(), bare],
        next: Some("0123456789abcdef0123456789abcdef.refund".into()),
    }
}

pub fn put() -> PutFunctionResponse {
    PutFunctionResponse {
        function: function(),
        changed: true,
    }
}

pub fn started() -> StartRunResponse {
    StartRunResponse {
        run_id: run_id(),
        duplicate: true,
    }
}

/// `run_page` with its second run on `v2`, between two on `v1`.
pub fn mixed_run_page() -> RunPage {
    let mut page = run_page();
    page.runs[1].code = "v2".into();
    page
}

/// A started run's summary with each field at or near its edge and no two alike, one an event
/// created whose error is a codeless body failure, `{}` on the wire, and one with no error.
pub fn run_page() -> RunPage {
    let started = RunSummary {
        run_id: run_id(),
        function: "charge".into(),
        code: "v1".into(),
        status: RunStatus::Failed,
        event_id: None,
        created_at: Timestamp::from_millis(1_700_000_000_003),
        created_by: format!("key:{}", &KEY[4..40]).parse().unwrap(),
        due_at: Some(Timestamp::from_millis(1_700_000_000_004)),
        execution: u32::MAX,
        lease_until: Some(Timestamp::from_millis(1_700_000_000_005)),
        steps: 1_000,
        step: Some("réserve\u{1}".into()),
        lost_leases: u32::MAX - 1,
        error: Some(ListedError {
            code: Some("ironflowx.step_order".into()),
            step: Some(StepRef {
                position: u32::MAX - 3,
                name: "débite\u{2}".into(),
            }),
        }),
        ended_at: Some(Timestamp::from_millis(1_700_000_000_006)),
        body_failures: u32::MAX - 2,
    };
    let triggered = RunSummary {
        event_id: Some(EVENT_ID.parse().unwrap()),
        status: RunStatus::Queued,
        created_by: "embedder:app".parse().unwrap(),
        due_at: None,
        lease_until: None,
        step: None,
        error: Some(ListedError {
            code: None,
            step: None,
        }),
        ended_at: None,
        execution: 0,
        steps: 0,
        lost_leases: 0,
        body_failures: 1,
        ..started.clone()
    };
    let clean = RunSummary {
        error: None,
        body_failures: 0,
        ..triggered.clone()
    };
    RunPage {
        runs: vec![started, triggered, clean],
        next: Some("0123456789abcdef0123456789abcdef.7".into()),
    }
}

/// A journal with every kind of entry, each field at or near its edge.
pub fn journal() -> RunJournal {
    let t = |ms| Timestamp::from_millis(1_700_000_000_000 + ms);
    let kinds = [
        JournalKind::Created {
            function: "charge".into(),
            code: "v1".into(),
            input: Some(DATA.into()),
            event_id: None,
            deadline: Some(t(1)),
        },
        JournalKind::Created {
            function: "charge".into(),
            code: "v2".into(),
            input: None,
            event_id: Some(EVENT_ID.parse().unwrap()),
            deadline: None,
        },
        JournalKind::Claimed {
            execution: u32::MAX,
            lease_until: t(3),
            lost_leases: None,
        },
        JournalKind::Claimed {
            execution: 2,
            lease_until: t(4),
            lost_leases: Some(u32::MAX - 1),
        },
        JournalKind::Released {
            execution: 3,
            due_at: t(5),
        },
        JournalKind::StepBegan {
            execution: 4,
            position: u32::MAX - 3,
            name: "réserve\u{1}".into(),
            once: true,
            input: Some(METADATA.into()),
            sleep_until: None,
            deadline: Some(Timestamp::from_millis(1_700_000_000_090)),
        },
        JournalKind::StepBegan {
            execution: 5,
            position: 1,
            name: "pay".into(),
            once: false,
            input: None,
            sleep_until: None,
            deadline: None,
        },
        JournalKind::StepCompleted {
            execution: 6,
            position: 2,
            output: DATA.into(),
        },
        JournalKind::StepFailed {
            execution: 7,
            position: 3,
            error: error(),
            attempt: u32::MAX - 2,
            due_at: Some(t(6)),
        },
        JournalKind::StepFailed {
            execution: 8,
            position: 4,
            error: RunError {
                code: None,
                ..error()
            },
            attempt: 1,
            due_at: None,
        },
        JournalKind::BodyFailed {
            execution: 9,
            error: RunError {
                step: None,
                ..error()
            },
            attempt: 2,
            due_at: t(7),
        },
        JournalKind::Completed {
            execution: 10,
            output: METADATA.into(),
        },
        JournalKind::Failed {
            execution: 11,
            error: error(),
            lost_leases: Some(10),
            body_failures: 0,
        },
        JournalKind::Failed {
            execution: 12,
            error: error(),
            lost_leases: None,
            body_failures: u32::MAX,
        },
        JournalKind::Relabelled {
            from: "v1".into(),
            to: "v2-hotfix".into(),
            execution: Some(u32::MAX),
        },
        JournalKind::Relabelled {
            from: "v2-hotfix".into(),
            to: "v3".into(),
            execution: None,
        },
    ];
    let entries = kinds.into_iter().zip(1..).map(|(kind, n)| JournalEntry {
        number: if n == 14 { u32::MAX } else { n },
        at: t(i64::from(n) * 10),
        by: if n % 2 == 0 {
            "embedder:app".parse().unwrap()
        } else {
            format!("key:{}", &KEY[4..40]).parse().unwrap()
        },
        kind,
    });
    RunJournal {
        entries: entries.collect(),
        next: Some(
            "0123456789abcdef0123456789abcdef.0190b5f0-0000-7000-8000-000000000001.7".into(),
        ),
    }
}

/// An explanation with every fact set, as no one reason sets them, and a reason from a later
/// release: a client reads it as text, through its facts.
pub fn explained() -> Explanation {
    Explanation {
        run_id: run_id(),
        status: RunStatus::Running,
        reason: "a_reason_from_a_later_release".into(),
        code: "v2-hotfix".into(),
        since: Some(Timestamp::from_millis(1_700_000_000_011)),
        queued_because: Some("relabelled".into()),
        function_code: Some("v3".into()),
        leased_on_label: Some(u64::MAX),
        due_at: Some(Timestamp::from_millis(1_700_000_000_012)),
        step: error().step,
        attempt: Some(u32::MAX - 4),
        max_attempts: Some(100),
        error: Some(error()),
        execution: Some(u32::MAX),
        held_by: Some("embedder:app".parse().unwrap()),
        lease_until: Some(Timestamp::from_millis(1_700_000_000_013)),
        step_deadline: Some(Timestamp::from_millis(1_700_000_000_016)),
        claimable_at: Some(Timestamp::from_millis(1_700_000_000_014)),
        lost_leases: Some(9),
        max_lost_leases: Some(10),
        ended_at: Some(Timestamp::from_millis(1_700_000_000_015)),
        forked_from: Some(ForkSource {
            run_id: run_id(),
            step: 1000,
        }),
        deadline: Some(Timestamp::from_millis(1_700_000_000_017)),
        next: vec![
            Next {
                operation: "RelabelRun".into(),
                request: RELABEL.into(),
                scope: Scope::Write,
                effect: "moves the run\u{1} ✗".into(),
            },
            Next {
                operation: "AnOperationFromALaterRelease".into(),
                request: METADATA.into(),
                scope: Scope::Read,
                effect: "\u{2028}".into(),
            },
        ],
    }
}

/// A relabel's answer: [`run`], changed.
pub fn relabelled() -> RelabelRunResponse {
    RelabelRunResponse {
        run: run(),
        changed: true,
    }
}

/// Each field at or near its edge, and no two alike.
pub fn run() -> Run {
    Run {
        forked_from: None,
        run_id: run_id(),
        function: "charge".into(),
        code: "v1".into(),
        status: RunStatus::Completed,
        input: Some(DATA.into()),
        created_at: Timestamp::from_millis(1_700_000_000_003),
        created_by: format!("key:{}", &KEY[4..40]).parse().unwrap(),
        due_at: Some(Timestamp::from_millis(1_700_000_000_004)),
        execution: u32::MAX,
        lease_until: Some(Timestamp::from_millis(1_700_000_000_005)),
        steps: 1_000,
        step: Some("réserve\u{1}".into()),
        lost_leases: u32::MAX - 1,
        body_failures: 2,
        output: Some(METADATA.into()),
        error: Some(error()),
        ended_at: Some(Timestamp::from_millis(1_700_000_000_006)),
        event_id: None,
        deadline: Some(Timestamp::from_millis(1_700_000_000_007)),
        step_deadline: Some(Timestamp::from_millis(1_700_000_000_017)),
        journal_length: u32::MAX - 2,
    }
}

/// A renewed lease beside a refused one, as a heartbeat answers both.
pub fn renewed() -> HeartbeatResponse {
    HeartbeatResponse {
        results: vec![
            Ok(Timestamp::from_millis(1_700_000_000_007)),
            Err(OpError {
                reason: None,
                kind: ErrorKind::Conflict,
                message: "the execution is over".into(),
                hint: Some("this execution is over".into()),
            }),
        ],
    }
}

pub fn released() -> Timestamp {
    Timestamp::from_millis(1_700_000_000_008)
}

pub fn claim() -> Option<Claim> {
    Some(Claim {
        lease: Lease {
            run: run_id(),
            execution: 7,
        },
        function: "charge".into(),
        code: "v1".into(),
        input: Some(DATA.into()),
        lease_until: Timestamp::from_millis(1_700_000_000_007),
        renew_after_seconds: 20,
        event: None,
    })
}

/// What `get_run` and `claim_run` answer when asked for the run an event created: `run()` and
/// `claim()` with the event in place of the input.
pub const TRIGGERED: &str = "triggered@v1";

pub fn triggered_run() -> Run {
    Run {
        input: None,
        event_id: Some(EVENT_ID.parse().unwrap()),
        error: Some(RunError {
            code: None,
            ..error()
        }),
        ..run()
    }
}

pub fn triggered_claim() -> Option<Claim> {
    claim().map(|c| Claim {
        input: None,
        event: Some(event()),
        ..c
    })
}

pub fn begun() -> BeginStepResponse {
    BeginStepResponse::Completed {
        output: DATA.into(),
    }
}

pub fn step_output() -> CompleteStepResponse {
    CompleteStepResponse::Completed {
        output: METADATA.into(),
    }
}

/// An error that names a step, every field set.
pub fn error() -> RunError {
    RunError {
        code: Some("ironflowx.step_order".into()),
        message: "lost\u{1} ✗".into(),
        step: Some(StepRef {
            position: u32::MAX - 3,
            name: "débite\u{2}".into(),
        }),
    }
}

pub fn run_end() -> RunEnd {
    RunEnd {
        run_id: run_id(),
        status: RunStatus::Failed,
        error: Some(error()),
    }
}

/// Records each call's key and request, then answers the error it was set to, or what its
/// operation's function above does, a `whoami` what it was set to.
pub struct Recording {
    pub keys: Mutex<Vec<Option<String>>>,
    /// Each as it prints.
    pub requests: Mutex<Vec<String>>,
    pub answer: Mutex<Result<Whoami, OpError>>,
    /// What a `get_event` answers instead.
    pub event: Mutex<Option<Event>>,
    /// What a `list_events` answers instead.
    pub page: Mutex<Option<EventPage>>,
    /// Whether a call waits for good instead.
    pub hangs: AtomicBool,
}

impl Recording {
    pub fn answering(answer: Result<Whoami, OpError>) -> Arc<Self> {
        Arc::new(Self {
            keys: Mutex::default(),
            requests: Mutex::default(),
            answer: Mutex::new(answer),
            event: Mutex::default(),
            page: Mutex::default(),
            hangs: AtomicBool::new(false),
        })
    }

    /// The keys of the calls since the last time this was asked.
    pub fn take(&self) -> Vec<Option<String>> {
        std::mem::take(&mut self.keys.lock().unwrap())
    }

    /// Their requests, likewise.
    pub fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }

    async fn record(&self, cx: &Call, req: impl fmt::Debug) -> Result<Whoami, OpError> {
        let key = cx.key().map(|k| k.expose().to_owned());
        self.keys.lock().unwrap().push(key);
        self.requests.lock().unwrap().push(format!("{req:?}"));
        if self.hangs.load(Relaxed) {
            std::future::pending::<()>().await;
        }
        self.answer.lock().unwrap().clone()
    }
}

macro_rules! recording_operations {
    ($(
        $service:ident {
            $($method:ident $operation:ident: $request:ty | wire::$wire_request:ident
                => $response:ty | $wire_response:ident,
                scope $scope:ident, $effect:ident;)*
        }
    )*) => {
        impl Operations for Recording {
            $($(
                async fn $method(&self, cx: &Call, req: $request) -> Result<$response, OpError> {
                    let answer = answers::$method(self, &req);
                    self.record(cx, req).await.map(answer)
                }
            )*)*
        }
    };
}

for_each_operation!(recording_operations);

/// Prepare the fixture before recording the call. The closure runs on a successful call.
mod answers {
    use super::*;

    pub(super) fn emit(_: &Recording, _: &EmitRequest) -> fn(Whoami) -> EmitResponse {
        |_| emitted()
    }

    pub(super) fn emit_batch(
        _: &Recording,
        req: &EmitBatchRequest,
    ) -> impl FnOnce(Whoami) -> EmitBatchResponse + use<> {
        let empty = req.items.is_empty();
        move |_| {
            if empty {
                EmitBatchResponse { items: vec![] }
            } else {
                batch()
            }
        }
    }

    pub(super) fn get_event(
        recording: &Recording,
        _: &GetEventRequest,
    ) -> impl FnOnce(Whoami) -> Event + use<> {
        let held = recording.event.lock().unwrap().clone();
        move |_| held.unwrap_or_else(event)
    }

    pub(super) fn list_events(
        recording: &Recording,
        _: &ListEventsRequest,
    ) -> impl FnOnce(Whoami) -> EventPage + use<> {
        let page = recording.page.lock().unwrap().clone();
        move |_| page.unwrap_or_else(event_page)
    }

    pub(super) fn whoami(_: &Recording, _: &WhoamiRequest) -> fn(Whoami) -> Whoami {
        |answer| answer
    }

    pub(super) fn list_environments(
        _: &Recording,
        _: &ListEnvironmentsRequest,
    ) -> fn(Whoami) -> Vec<Environment> {
        |_| environments()
    }

    pub(super) fn create_key(_: &Recording, _: &CreateKeyRequest) -> fn(Whoami) -> CreatedKey {
        |_| created()
    }

    pub(super) fn list_keys(_: &Recording, _: &ListKeysRequest) -> fn(Whoami) -> KeyPage {
        |_| key_page()
    }

    pub(super) fn revoke_key(_: &Recording, _: &RevokeKeyRequest) -> fn(Whoami) {
        |_| ()
    }

    pub(super) fn put_function(
        _: &Recording,
        _: &PutFunctionRequest,
    ) -> fn(Whoami) -> PutFunctionResponse {
        |_| put()
    }

    pub(super) fn get_function(_: &Recording, _: &GetFunctionRequest) -> fn(Whoami) -> Function {
        |_| function()
    }

    pub(super) fn list_functions(
        _: &Recording,
        _: &ListFunctionsRequest,
    ) -> fn(Whoami) -> FunctionPage {
        |_| function_page()
    }

    pub(super) fn fork_run(_: &Recording, _: &ForkRunRequest) -> fn(Whoami) -> ForkRunResponse {
        |_| started()
    }

    pub(super) fn start_run(_: &Recording, _: &StartRunRequest) -> fn(Whoami) -> StartRunResponse {
        |_| started()
    }

    pub(super) fn get_run(
        _: &Recording,
        req: &GetRunRequest,
    ) -> impl FnOnce(Whoami) -> Run + use<> {
        let answer = if req.run_id == TRIGGERED {
            triggered_run()
        } else {
            run()
        };
        move |_| answer
    }

    /// `run_page`, or with a function of `TRIGGERED`, `mixed_run_page`.
    pub(super) fn list_runs(
        _: &Recording,
        req: &ListRunsRequest,
    ) -> impl FnOnce(Whoami) -> RunPage + use<> {
        let answer = if req.function.as_deref() == Some(TRIGGERED) {
            mixed_run_page()
        } else {
            run_page()
        };
        move |_| answer
    }

    pub(super) fn get_run_journal(
        _: &Recording,
        _: &GetRunJournalRequest,
    ) -> fn(Whoami) -> RunJournal {
        |_| journal()
    }

    pub(super) fn explain_run(_: &Recording, _: &ExplainRunRequest) -> fn(Whoami) -> Explanation {
        |_| explained()
    }

    pub(super) fn relabel_run(
        _: &Recording,
        _: &RelabelRunRequest,
    ) -> fn(Whoami) -> RelabelRunResponse {
        |_| relabelled()
    }

    pub(super) fn claim_run(
        _: &Recording,
        req: &ClaimRunRequest,
    ) -> impl FnOnce(Whoami) -> Option<Claim> + use<> {
        let answer = if req.functions == [TRIGGERED] {
            triggered_claim()
        } else {
            claim()
        };
        move |_| answer
    }

    pub(super) fn begin_step(
        _: &Recording,
        _: &BeginStepRequest,
    ) -> fn(Whoami) -> BeginStepResponse {
        |_| begun()
    }

    pub(super) fn complete_step(
        _: &Recording,
        _: &CompleteStepRequest,
    ) -> fn(Whoami) -> CompleteStepResponse {
        |_| step_output()
    }

    pub(super) fn fail_step(_: &Recording, _: &FailStepRequest) -> fn(Whoami) -> FailStepResponse {
        |_| FailStepResponse::Failed { error: error() }
    }

    pub(super) fn complete_run(_: &Recording, _: &CompleteRunRequest) -> fn(Whoami) -> RunEnd {
        |_| run_end()
    }

    pub(super) fn fail_run(_: &Recording, _: &FailRunRequest) -> fn(Whoami) -> FailRunResponse {
        |_| FailRunResponse::Retry { due_at: released() }
    }

    pub(super) fn heartbeat(
        _: &Recording,
        _: &HeartbeatRequest,
    ) -> fn(Whoami) -> HeartbeatResponse {
        |_| renewed()
    }

    pub(super) fn release_run(_: &Recording, _: &ReleaseRunRequest) -> fn(Whoami) -> Timestamp {
        |_| released()
    }
}

pub struct Ready(pub Arc<Mutex<Result<(), WaitingOn>>>);

impl Readiness for Ready {
    async fn ready(&self) -> Result<(), WaitingOn> {
        *self.0.lock().unwrap()
    }
}

pub type TestSlot = Slot<Recording, Ready>;

/// Serves the door of `slot` on a port of its own.
pub async fn serve(slot: Arc<TestSlot>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router(slot)).await });
    addr
}

/// Serves the door of an open slot that answers `answer`.
pub async fn serving(answer: Result<Whoami, OpError>) -> (SocketAddr, Arc<Recording>) {
    let operations = Recording::answering(answer);
    let slot = Arc::new(Slot::starting());
    slot.open(operations.clone(), Ready(Arc::new(Mutex::new(Ok(())))));
    (serve(slot).await, operations)
}
