//! The wire: the messages generated from the proto, and their mapping to the domain types. What
//! arrives is validated here, once, for the door and the client alike (D53).

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp as WireTime;
use connectrpc::ConnectError;
#[cfg(feature = "server")]
use connectrpc::{ErrorCode, ErrorDetail};
use ironflowx_core::{
    Address, ContentType, Emitter, ErrorKind, KeyId, KeyOrigin, ParseError, Scope, Secret,
    Timestamp,
    limits::{MAX_FUNCTION_NAME_BYTES, MAX_STEPS},
};

use crate::{KeyStatus, OpError, RunStatus};

#[allow(
    clippy::wrong_self_convention,
    reason = "generated getter for the wire field from_step"
)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/wire.rs"));
}

pub use generated::ironflowx::v1::{
    BeginStepRequest, BeginStepResponse, Claim, ClaimRunRequest, ClaimRunResponse,
    CompleteRunRequest, CompleteRunResponse, CompleteStepRequest, CompleteStepResponse,
    CreateKeyRequest, CreateKeyResponse, EmitBatchItem, EmitBatchRequest, EmitBatchResponse,
    EmitRequest, EmitResponse, Ended, Environment, ErrorInfo, Event, ExplainRunRequest,
    Explanation, FailRunRequest, FailRunResponse, FailStepRequest, FailStepResponse,
    ForkRunRequest, ForkRunResponse, ForkSource, ForkTarget, Function, GetEventRequest,
    GetFunctionRequest, GetRunJournalRequest, GetRunJournalResponse, GetRunRequest,
    HeartbeatRequest, HeartbeatResponse, HeartbeatResult, JournalBodyFailed, JournalCarried,
    JournalClaimed, JournalCompleted, JournalCreated, JournalEntry, JournalFailed, JournalForked,
    JournalRelabelled, JournalReleased, JournalStepBegan, JournalStepCompleted, JournalStepFailed,
    KeyInfo, ListEnvironmentsRequest, ListEnvironmentsResponse, ListEventsRequest,
    ListEventsResponse, ListFunctionsRequest, ListFunctionsResponse, ListKeysRequest,
    ListKeysResponse, ListRunsRequest, ListRunsResponse, ListedError, Next, PutFunctionRequest,
    PutFunctionResponse, RelabelRunRequest, RelabelRunResponse, ReleaseRunRequest,
    ReleaseRunResponse, Renewed, Retry, RevokeKeyRequest, RevokeKeyResponse, Run, RunEnd, RunError,
    RunSummary, Sleeping, StartRunRequest, StartRunResponse, StepCompleted, StepFailed, StepRef,
    StepRun, WhoamiRequest, WhoamiResponse, begin_step_request, begin_step_response,
    complete_step_response, emit_batch_item, fail_run_response, fail_step_response,
    heartbeat_result, journal_entry,
};
#[cfg(feature = "server")]
pub use generated::ironflowx::v1::{
    EnvironmentService, EnvironmentServiceServer, EventService, EventServiceServer,
    ExecutionService, ExecutionServiceServer, FunctionService, FunctionServiceServer,
    IdentityService, IdentityServiceServer, KeyService, KeyServiceServer, RunService,
    RunServiceServer,
};
#[cfg(feature = "client")]
pub use generated::ironflowx::v1::{
    EnvironmentServiceClient, EventServiceClient, ExecutionServiceClient, FunctionServiceClient,
    IdentityServiceClient, KeyServiceClient, RunServiceClient,
};

/// The compiled proto, as an encoded `FileDescriptorSet`: every file, its imports and their custom
/// options.
#[cfg(feature = "wire")]
pub const FILE_DESCRIPTOR_SET: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/descriptors.bin"));

/// The most a request body or a message holds, in the door and the client:
/// [`limits::MAX_MESSAGE_BYTES`](crate::limits::MAX_MESSAGE_BYTES).
pub const MAX_MESSAGE: usize = crate::limits::MAX_MESSAGE_BYTES;

/// Sent for a credential that is no key, so the engine answers it as malformed.
pub const MALFORMED_KEY: &str = "malformed";

const ERROR_INFO: &str = "ironflowx.v1.ErrorInfo";

/// An answer whose fields are not what the proto says they hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undecodable;

impl fmt::Display for Undecodable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the answer does not decode")
    }
}

impl std::error::Error for Undecodable {}

impl TryFrom<EmitRequest> for crate::EmitRequest {
    type Error = OpError;

    fn try_from(r: EmitRequest) -> Result<Self, OpError> {
        let content_type = r
            .content_type
            .map(|t| t.parse().map_err(|_| unknown_content_type()));
        Ok(Self {
            name: r.name,
            data: r.data.map(String::into_bytes),
            content_type: content_type.transpose()?,
            metadata: r.metadata.map(String::into_bytes),
            version: r.version,
            idempotency_key: r.idempotency_key,
        })
    }
}

impl TryFrom<crate::EmitRequest> for EmitRequest {
    type Error = OpError;

    fn try_from(r: crate::EmitRequest) -> Result<Self, OpError> {
        let text = |bytes: Option<Vec<u8>>, refused| {
            let text = bytes.map(String::from_utf8).transpose();
            text.map_err(|_| invalid(refused))
        };
        Ok(Self {
            name: r.name,
            data: text(r.data, "event data is not UTF-8")?,
            metadata: text(r.metadata, "event metadata is not UTF-8")?,
            version: r.version,
            idempotency_key: r.idempotency_key,
            content_type: r.content_type.map(|t| t.as_str().to_owned()),
            ..Self::default()
        })
    }
}

impl From<crate::EmitResponse> for EmitResponse {
    fn from(a: crate::EmitResponse) -> Self {
        Self {
            event_id: a.event_id.to_string(),
            duplicate: a.duplicate,
            ..Self::default()
        }
    }
}

impl TryFrom<EmitResponse> for crate::EmitResponse {
    type Error = Undecodable;

    fn try_from(a: EmitResponse) -> Result<Self, Undecodable> {
        Ok(Self {
            event_id: a.event_id.parse().map_err(|_| Undecodable)?,
            duplicate: a.duplicate,
        })
    }
}

impl TryFrom<EmitBatchRequest> for crate::EmitBatchRequest {
    type Error = OpError;

    fn try_from(r: EmitBatchRequest) -> Result<Self, OpError> {
        let items = r.items.into_iter().map(TryInto::try_into);
        Ok(Self {
            items: items.collect::<Result<_, _>>()?,
        })
    }
}

/// One item the wire cannot carry refuses the whole batch.
impl TryFrom<crate::EmitBatchRequest> for EmitBatchRequest {
    type Error = OpError;

    fn try_from(r: crate::EmitBatchRequest) -> Result<Self, OpError> {
        let items = r.items.into_iter().map(TryInto::try_into);
        Ok(Self {
            items: items.collect::<Result<_, _>>()?,
            ..Self::default()
        })
    }
}

impl From<crate::EmitBatchResponse> for EmitBatchResponse {
    fn from(a: crate::EmitBatchResponse) -> Self {
        let item = |item: Result<crate::EmitResponse, OpError>| EmitBatchItem {
            result: match item {
                Ok(ok) => EmitResponse::from(ok).into(),
                Err(e) => ErrorInfo::from(&e).into(),
            },
            ..EmitBatchItem::default()
        };
        Self {
            items: a.items.into_iter().map(item).collect(),
            ..Self::default()
        }
    }
}

impl TryFrom<EmitBatchResponse> for crate::EmitBatchResponse {
    type Error = Undecodable;

    fn try_from(a: EmitBatchResponse) -> Result<Self, Undecodable> {
        let item = |item: EmitBatchItem| match item.result.ok_or(Undecodable)? {
            emit_batch_item::Result::Ok(ok) => Ok(Ok((*ok).try_into()?)),
            emit_batch_item::Result::Error(e) => Ok(Err((*e).try_into()?)),
        };
        let items = a.items.into_iter().map(item);
        Ok(Self {
            items: items.collect::<Result<_, _>>()?,
        })
    }
}

impl TryFrom<GetEventRequest> for crate::GetEventRequest {
    type Error = OpError;

    fn try_from(r: GetEventRequest) -> Result<Self, OpError> {
        match (r.event_id, r.idempotency_key) {
            (Some(id), None) => Ok(Self::EventId(id)),
            (None, Some(key)) => Ok(Self::IdempotencyKey(key)),
            _ => Err(invalid(
                "supply exactly one of event_id and idempotency_key",
            )),
        }
    }
}

impl TryFrom<crate::GetEventRequest> for GetEventRequest {
    type Error = OpError;

    fn try_from(r: crate::GetEventRequest) -> Result<Self, OpError> {
        let mut wire = Self::default();
        match r {
            crate::GetEventRequest::EventId(id) => wire.event_id = Some(id),
            crate::GetEventRequest::IdempotencyKey(key) => wire.idempotency_key = Some(key),
        }
        Ok(wire)
    }
}

impl From<crate::Event> for Event {
    fn from(e: crate::Event) -> Self {
        // Not `expect`, which prints the bytes.
        let text = |bytes| match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => panic!("a stored event is not UTF-8 (LED-5)"),
        };
        Self {
            event_id: e.event_id.to_string(),
            name: e.name,
            data: Some(text(e.data)),
            metadata: e.metadata.map(text),
            version: e.version,
            idempotency_key: e.idempotency_key,
            time: Some(sent_time(e.time)).into(),
            emitted_by: e.emitted_by.to_string(),
            content_type: e.content_type.map(|t| t.as_str().to_owned()),
            ..Self::default()
        }
    }
}

impl TryFrom<Event> for crate::Event {
    type Error = Undecodable;

    fn try_from(e: Event) -> Result<Self, Undecodable> {
        Ok(Self {
            event_id: e.event_id.parse().map_err(|_| Undecodable)?,
            name: e.name,
            data: e.data.ok_or(Undecodable)?.into_bytes(),
            content_type: e
                .content_type
                .map(|t| t.parse().map_err(|_| Undecodable))
                .transpose()?,
            metadata: e.metadata.map(String::into_bytes),
            version: e.version,
            idempotency_key: e.idempotency_key,
            time: read_time(e.time.into_option().ok_or(Undecodable)?)?,
            emitted_by: e.emitted_by.parse().map_err(|_| Undecodable)?,
        })
    }
}

impl TryFrom<ListEventsRequest> for crate::ListEventsRequest {
    type Error = OpError;

    fn try_from(r: ListEventsRequest) -> Result<Self, OpError> {
        Ok(Self {
            limit: read_limit(r.limit)?,
            cursor: r.cursor,
            name: r.name,
        })
    }
}

impl TryFrom<crate::ListEventsRequest> for ListEventsRequest {
    type Error = OpError;

    fn try_from(r: crate::ListEventsRequest) -> Result<Self, OpError> {
        Ok(Self {
            limit: r.limit.map(NonZeroU32::get),
            cursor: r.cursor,
            name: r.name,
            ..Self::default()
        })
    }
}

impl From<crate::EventPage> for ListEventsResponse {
    fn from(a: crate::EventPage) -> Self {
        Self {
            events: a.events.into_iter().map(Event::from).collect(),
            next: a.next,
            ..Self::default()
        }
    }
}

impl TryFrom<ListEventsResponse> for crate::EventPage {
    type Error = Undecodable;

    fn try_from(a: ListEventsResponse) -> Result<Self, Undecodable> {
        let events = a.events.into_iter().map(TryInto::try_into);
        Ok(Self {
            events: events.collect::<Result<_, _>>()?,
            next: a.next,
        })
    }
}

impl TryFrom<WhoamiRequest> for crate::WhoamiRequest {
    type Error = OpError;

    fn try_from(_: WhoamiRequest) -> Result<Self, OpError> {
        Ok(Self {})
    }
}

impl TryFrom<crate::WhoamiRequest> for WhoamiRequest {
    type Error = OpError;

    fn try_from(_: crate::WhoamiRequest) -> Result<Self, OpError> {
        Ok(Self::default())
    }
}

impl From<crate::Whoami> for WhoamiResponse {
    fn from(a: crate::Whoami) -> Self {
        Self {
            key_id: a.key_id.map(|id| id.to_string()),
            scopes: sent_scopes(&a.scopes),
            environment: a.environment.to_string(),
            expires_at: a.expires_at.map(sent_time).into(),
            ..Self::default()
        }
    }
}

impl TryFrom<WhoamiResponse> for crate::Whoami {
    type Error = Undecodable;

    fn try_from(a: WhoamiResponse) -> Result<Self, Undecodable> {
        Ok(Self {
            key_id: a
                .key_id
                .map(|id| id.parse())
                .transpose()
                .map_err(|_| Undecodable)?,
            scopes: read_scopes(&a.scopes).map_err(|_| Undecodable)?,
            environment: address(&a.environment)?,
            expires_at: a.expires_at.into_option().map(read_time).transpose()?,
        })
    }
}

impl TryFrom<ListEnvironmentsRequest> for crate::ListEnvironmentsRequest {
    type Error = OpError;

    fn try_from(_: ListEnvironmentsRequest) -> Result<Self, OpError> {
        Ok(Self {})
    }
}

impl TryFrom<crate::ListEnvironmentsRequest> for ListEnvironmentsRequest {
    type Error = OpError;

    fn try_from(_: crate::ListEnvironmentsRequest) -> Result<Self, OpError> {
        Ok(Self::default())
    }
}

impl From<Vec<crate::Environment>> for ListEnvironmentsResponse {
    fn from(a: Vec<crate::Environment>) -> Self {
        Self {
            environments: a.into_iter().map(Environment::from).collect(),
            ..Self::default()
        }
    }
}

impl TryFrom<ListEnvironmentsResponse> for Vec<crate::Environment> {
    type Error = Undecodable;

    fn try_from(a: ListEnvironmentsResponse) -> Result<Self, Undecodable> {
        a.environments.into_iter().map(TryInto::try_into).collect()
    }
}

impl From<crate::Environment> for Environment {
    fn from(e: crate::Environment) -> Self {
        Self {
            env: e.env.to_string(),
            name: e.name,
            address: e.address.to_string(),
            project_id: e.project_id.to_string(),
            created_at: Some(sent_time(e.created_at)).into(),
            ..Self::default()
        }
    }
}

impl TryFrom<Environment> for crate::Environment {
    type Error = Undecodable;

    fn try_from(e: Environment) -> Result<Self, Undecodable> {
        Ok(Self {
            env: e.env.parse().map_err(|_| Undecodable)?,
            name: e.name,
            address: address(&e.address)?,
            project_id: e.project_id.parse().map_err(|_| Undecodable)?,
            created_at: read_time(e.created_at.into_option().ok_or(Undecodable)?)?,
        })
    }
}

impl TryFrom<CreateKeyRequest> for crate::CreateKeyRequest {
    type Error = OpError;

    fn try_from(r: CreateKeyRequest) -> Result<Self, OpError> {
        let expires_at = r.expires_at.into_option().map(read_time).transpose();
        Ok(Self {
            scopes: read_scopes(&r.scopes)
                .map_err(|_| invalid("a scope is read, write, admin or execute"))?,
            expires_at: expires_at.map_err(|_| no_time())?,
            label: r.label,
            if_label_absent: r.if_label_absent,
        })
    }
}

impl TryFrom<crate::CreateKeyRequest> for CreateKeyRequest {
    type Error = OpError;

    fn try_from(r: crate::CreateKeyRequest) -> Result<Self, OpError> {
        Ok(Self {
            scopes: sent_scopes(&r.scopes),
            expires_at: r.expires_at.map(sent_exactly).transpose()?.into(),
            label: r.label,
            if_label_absent: r.if_label_absent,
            ..Self::default()
        })
    }
}

/// To send, or to print as the answer of `keys create`: the one message that holds a key (TEN-3).
impl From<crate::CreatedKey> for CreateKeyResponse {
    fn from(a: crate::CreatedKey) -> Self {
        Self {
            key: a.key.expose().to_owned(),
            info: Some(KeyInfo::from(a.info)).into(),
            ..Self::default()
        }
    }
}

impl TryFrom<CreateKeyResponse> for crate::CreatedKey {
    type Error = Undecodable;

    fn try_from(a: CreateKeyResponse) -> Result<Self, Undecodable> {
        // First, so that it is zeroed whatever the rest holds.
        let key = Secret::new(a.key);
        let info = a.info.into_option().ok_or(Undecodable)?;
        // `ixk_<key ID>_<secret>` (D46), by the rule credentials parse one: one that no engine
        // accepts, or of another ID, is lost.
        let secret = key
            .expose()
            .strip_prefix("ixk_")
            .and_then(|rest| rest.strip_prefix(&*info.key_id)?.strip_prefix('_'));
        let encoded = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        let canonical = |s: &str| s.ends_with(|c| "AEIMQUYcgkosw048".contains(c));
        if !secret.is_some_and(|s| s.len() == 43 && s.bytes().all(encoded) && canonical(s)) {
            return Err(Undecodable);
        }
        Ok(Self {
            key,
            info: info.try_into()?,
        })
    }
}

impl From<crate::KeyInfo> for KeyInfo {
    fn from(k: crate::KeyInfo) -> Self {
        Self {
            key_id: k.key_id.to_string(),
            label: k.label,
            scopes: sent_scopes(&k.scopes),
            origin: origin(k.origin).to_owned(),
            created_by: k.created_by.map(|by| sent_creator(&by)),
            created_at: Some(sent_time(k.created_at)).into(),
            expires_at: k.expires_at.map(sent_time).into(),
            status: status(k.status).to_owned(),
            ..Self::default()
        }
    }
}

impl TryFrom<KeyInfo> for crate::KeyInfo {
    type Error = Undecodable;

    fn try_from(k: KeyInfo) -> Result<Self, Undecodable> {
        Ok(Self {
            key_id: k.key_id.parse().map_err(|_| Undecodable)?,
            label: k.label,
            scopes: read_scopes(&k.scopes).map_err(|_| Undecodable)?,
            origin: ORIGINS
                .into_iter()
                .find(|o| origin(*o) == k.origin)
                .ok_or(Undecodable)?,
            created_by: k.created_by.as_deref().map(read_creator).transpose()?,
            created_at: read_time(k.created_at.into_option().ok_or(Undecodable)?)?,
            expires_at: k.expires_at.into_option().map(read_time).transpose()?,
            status: STATUSES
                .into_iter()
                .find(|s| status(*s) == k.status)
                .ok_or(Undecodable)?,
        })
    }
}

impl TryFrom<ListKeysRequest> for crate::ListKeysRequest {
    type Error = OpError;

    fn try_from(r: ListKeysRequest) -> Result<Self, OpError> {
        Ok(Self {
            limit: read_limit(r.limit)?,
            cursor: r.cursor,
            label: r.label,
        })
    }
}

impl TryFrom<crate::ListKeysRequest> for ListKeysRequest {
    type Error = OpError;

    fn try_from(r: crate::ListKeysRequest) -> Result<Self, OpError> {
        Ok(Self {
            limit: r.limit.map(NonZeroU32::get),
            cursor: r.cursor,
            label: r.label,
            ..Self::default()
        })
    }
}

impl From<crate::KeyPage> for ListKeysResponse {
    fn from(a: crate::KeyPage) -> Self {
        Self {
            keys: a.keys.into_iter().map(KeyInfo::from).collect(),
            next: a.next,
            ..Self::default()
        }
    }
}

impl TryFrom<ListKeysResponse> for crate::KeyPage {
    type Error = Undecodable;

    fn try_from(a: ListKeysResponse) -> Result<Self, Undecodable> {
        let keys = a.keys.into_iter().map(TryInto::try_into);
        Ok(Self {
            keys: keys.collect::<Result<_, _>>()?,
            next: a.next,
        })
    }
}

impl TryFrom<RevokeKeyRequest> for crate::RevokeKeyRequest {
    type Error = OpError;

    fn try_from(r: RevokeKeyRequest) -> Result<Self, OpError> {
        Ok(Self { key_id: r.key_id })
    }
}

impl TryFrom<crate::RevokeKeyRequest> for RevokeKeyRequest {
    type Error = OpError;

    fn try_from(r: crate::RevokeKeyRequest) -> Result<Self, OpError> {
        Ok(Self {
            key_id: r.key_id,
            ..Self::default()
        })
    }
}

impl From<()> for RevokeKeyResponse {
    fn from((): ()) -> Self {
        Self::default()
    }
}

impl TryFrom<RevokeKeyResponse> for () {
    type Error = Undecodable;

    fn try_from(_: RevokeKeyResponse) -> Result<Self, Undecodable> {
        Ok(())
    }
}

impl TryFrom<PutFunctionRequest> for crate::PutFunctionRequest {
    type Error = OpError;

    fn try_from(r: PutFunctionRequest) -> Result<Self, OpError> {
        Ok(Self {
            name: r.name,
            code: r.code,
            triggers: r.triggers,
            max_attempts: r.max_attempts,
            first_delay_seconds: r.first_delay_seconds,
            max_delay_seconds: r.max_delay_seconds,
            run_timeout_seconds: r.run_timeout_seconds,
            step_timeout_seconds: r.step_timeout_seconds,
        })
    }
}

impl TryFrom<crate::PutFunctionRequest> for PutFunctionRequest {
    type Error = OpError;

    fn try_from(r: crate::PutFunctionRequest) -> Result<Self, OpError> {
        Ok(Self {
            name: r.name,
            code: r.code,
            triggers: r.triggers,
            max_attempts: r.max_attempts,
            first_delay_seconds: r.first_delay_seconds,
            max_delay_seconds: r.max_delay_seconds,
            run_timeout_seconds: r.run_timeout_seconds,
            step_timeout_seconds: r.step_timeout_seconds,
            ..Self::default()
        })
    }
}

impl From<crate::PutFunctionResponse> for PutFunctionResponse {
    fn from(a: crate::PutFunctionResponse) -> Self {
        Self {
            function: Some(Function::from(a.function)).into(),
            changed: a.changed,
            ..Self::default()
        }
    }
}

impl TryFrom<PutFunctionResponse> for crate::PutFunctionResponse {
    type Error = Undecodable;

    fn try_from(a: PutFunctionResponse) -> Result<Self, Undecodable> {
        Ok(Self {
            function: a.function.into_option().ok_or(Undecodable)?.try_into()?,
            changed: a.changed,
        })
    }
}

impl TryFrom<GetFunctionRequest> for crate::GetFunctionRequest {
    type Error = OpError;

    fn try_from(r: GetFunctionRequest) -> Result<Self, OpError> {
        Ok(Self { name: r.name })
    }
}

impl TryFrom<crate::GetFunctionRequest> for GetFunctionRequest {
    type Error = OpError;

    fn try_from(r: crate::GetFunctionRequest) -> Result<Self, OpError> {
        Ok(Self {
            name: r.name,
            ..Self::default()
        })
    }
}

impl TryFrom<ListFunctionsRequest> for crate::ListFunctionsRequest {
    type Error = OpError;

    fn try_from(r: ListFunctionsRequest) -> Result<Self, OpError> {
        Ok(Self {
            limit: read_limit(r.limit)?,
            cursor: r.cursor,
        })
    }
}

impl TryFrom<crate::ListFunctionsRequest> for ListFunctionsRequest {
    type Error = OpError;

    fn try_from(r: crate::ListFunctionsRequest) -> Result<Self, OpError> {
        Ok(Self {
            limit: r.limit.map(NonZeroU32::get),
            cursor: r.cursor,
            ..Self::default()
        })
    }
}

impl From<crate::FunctionPage> for ListFunctionsResponse {
    fn from(a: crate::FunctionPage) -> Self {
        Self {
            functions: a.functions.into_iter().map(Function::from).collect(),
            next: a.next,
            ..Self::default()
        }
    }
}

impl TryFrom<ListFunctionsResponse> for crate::FunctionPage {
    type Error = Undecodable;

    fn try_from(a: ListFunctionsResponse) -> Result<Self, Undecodable> {
        let functions = a.functions.into_iter().map(TryInto::try_into);
        Ok(Self {
            functions: functions.collect::<Result<_, _>>()?,
            next: a.next,
        })
    }
}

impl From<crate::Function> for Function {
    fn from(f: crate::Function) -> Self {
        Self {
            name: f.name,
            code: f.code,
            triggers: f.triggers,
            max_attempts: f.max_attempts,
            first_delay_seconds: f.first_delay_seconds,
            max_delay_seconds: f.max_delay_seconds,
            put_at: Some(sent_time(f.put_at)).into(),
            put_by: f.put_by.to_string(),
            run_timeout_seconds: f.run_timeout_seconds,
            step_timeout_seconds: f.step_timeout_seconds,
            ..Self::default()
        }
    }
}

impl TryFrom<Function> for crate::Function {
    type Error = Undecodable;

    fn try_from(f: Function) -> Result<Self, Undecodable> {
        Ok(Self {
            name: f.name,
            code: f.code,
            triggers: f.triggers,
            max_attempts: f.max_attempts,
            first_delay_seconds: f.first_delay_seconds,
            max_delay_seconds: f.max_delay_seconds,
            put_at: read_time(f.put_at.into_option().ok_or(Undecodable)?)?,
            put_by: f.put_by.parse().map_err(|_| Undecodable)?,
            run_timeout_seconds: f.run_timeout_seconds,
            step_timeout_seconds: f.step_timeout_seconds,
        })
    }
}

impl TryFrom<ForkRunRequest> for crate::ForkRunRequest {
    type Error = OpError;
    fn try_from(r: ForkRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            from_step: r.from_step,
            code: r.code,
            idempotency_key: r.idempotency_key,
        })
    }
}

impl From<crate::ForkRunRequest> for ForkRunRequest {
    fn from(r: crate::ForkRunRequest) -> Self {
        Self {
            run_id: r.run_id,
            from_step: r.from_step,
            code: r.code,
            idempotency_key: r.idempotency_key,
            ..Self::default()
        }
    }
}

impl From<crate::ForkRunResponse> for ForkRunResponse {
    fn from(r: crate::ForkRunResponse) -> Self {
        Self {
            run_id: r.run_id.to_string(),
            duplicate: r.duplicate,
            ..Self::default()
        }
    }
}

impl TryFrom<ForkRunResponse> for crate::ForkRunResponse {
    type Error = Undecodable;
    fn try_from(r: ForkRunResponse) -> Result<Self, Undecodable> {
        Ok(Self {
            run_id: r.run_id.parse().map_err(|_| Undecodable)?,
            duplicate: r.duplicate,
        })
    }
}

impl From<crate::ForkSource> for ForkSource {
    fn from(s: crate::ForkSource) -> Self {
        Self {
            run_id: s.run_id.to_string(),
            step: s.step,
            ..Self::default()
        }
    }
}

fn read_fork_step(step: u32) -> Result<u32, Undecodable> {
    (1..=ironflowx_core::limits::MAX_STEPS + 1)
        .contains(&step)
        .then_some(step)
        .ok_or(Undecodable)
}

impl TryFrom<ForkSource> for crate::ForkSource {
    type Error = Undecodable;
    fn try_from(s: ForkSource) -> Result<Self, Undecodable> {
        Ok(Self {
            run_id: s.run_id.parse().map_err(|_| Undecodable)?,
            step: read_fork_step(s.step)?,
        })
    }
}

impl TryFrom<StartRunRequest> for crate::StartRunRequest {
    type Error = OpError;

    fn try_from(r: StartRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            function: r.function,
            input: r.input.map(String::into_bytes),
            idempotency_key: r.idempotency_key,
        })
    }
}

impl TryFrom<crate::StartRunRequest> for StartRunRequest {
    type Error = OpError;

    fn try_from(r: crate::StartRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            function: r.function,
            input: json_text(r.input, "a run input is not UTF-8")?,
            idempotency_key: r.idempotency_key,
            ..Self::default()
        })
    }
}

impl From<crate::StartRunResponse> for StartRunResponse {
    fn from(a: crate::StartRunResponse) -> Self {
        Self {
            run_id: a.run_id.to_string(),
            duplicate: a.duplicate,
            ..Self::default()
        }
    }
}

impl TryFrom<StartRunResponse> for crate::StartRunResponse {
    type Error = Undecodable;

    fn try_from(a: StartRunResponse) -> Result<Self, Undecodable> {
        Ok(Self {
            run_id: a.run_id.parse().map_err(|_| Undecodable)?,
            duplicate: a.duplicate,
        })
    }
}

impl TryFrom<GetRunRequest> for crate::GetRunRequest {
    type Error = OpError;

    fn try_from(r: GetRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            seen_journal_length: r.seen_journal_length,
            wait_seconds: r.wait_seconds,
        })
    }
}

impl TryFrom<crate::GetRunRequest> for GetRunRequest {
    type Error = OpError;

    fn try_from(r: crate::GetRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            seen_journal_length: r.seen_journal_length,
            wait_seconds: r.wait_seconds,
            ..Self::default()
        })
    }
}

impl TryFrom<GetRunJournalRequest> for crate::GetRunJournalRequest {
    type Error = OpError;

    fn try_from(r: GetRunJournalRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            position: r.position,
            limit: read_limit(r.limit)?,
            cursor: r.cursor,
        })
    }
}

impl TryFrom<crate::GetRunJournalRequest> for GetRunJournalRequest {
    type Error = OpError;

    fn try_from(r: crate::GetRunJournalRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            position: r.position,
            limit: r.limit.map(NonZeroU32::get),
            cursor: r.cursor,
            ..Self::default()
        })
    }
}

impl TryFrom<ExplainRunRequest> for crate::ExplainRunRequest {
    type Error = OpError;

    fn try_from(r: ExplainRunRequest) -> Result<Self, OpError> {
        Ok(Self { run_id: r.run_id })
    }
}

impl TryFrom<crate::ExplainRunRequest> for ExplainRunRequest {
    type Error = OpError;

    fn try_from(r: crate::ExplainRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            ..Self::default()
        })
    }
}

impl From<crate::Explanation> for Explanation {
    fn from(e: crate::Explanation) -> Self {
        let step = |s: crate::StepRef| StepRef {
            position: s.position,
            name: s.name,
            ..StepRef::default()
        };
        let next = |n: crate::Next| Next {
            operation: n.operation,
            request: Some(n.request),
            scope: n.scope.to_string(),
            effect: n.effect,
            ..Next::default()
        };
        Self {
            run_id: e.run_id.to_string(),
            status: run_status(e.status).to_owned(),
            reason: e.reason,
            code: e.code,
            since: e.since.map(sent_time).into(),
            queued_because: e.queued_because,
            function_code: e.function_code,
            leased_on_label: e.leased_on_label,
            due_at: e.due_at.map(sent_time).into(),
            step: e.step.map(step).into(),
            attempt: e.attempt,
            max_attempts: e.max_attempts,
            error: e.error.map(run_error).into(),
            execution: e.execution,
            held_by: e.held_by.map(|by| by.to_string()),
            lease_until: e.lease_until.map(sent_time).into(),
            step_deadline: e.step_deadline.map(sent_time).into(),
            claimable_at: e.claimable_at.map(sent_time).into(),
            lost_leases: e.lost_leases,
            max_lost_leases: e.max_lost_leases,
            ended_at: e.ended_at.map(sent_time).into(),
            forked_from: e.forked_from.map(Into::into).into(),
            deadline: e.deadline.map(sent_time).into(),
            next: e.next.into_iter().map(next).collect(),
            ..Self::default()
        }
    }
}

/// Whether an explanation can be read: a reason, a label and each next's operation and effect
/// named, a relabel only as the engine offers it, and a reason of this release on the status it
/// explains, with every fact it always has. A reason of a later release passes on its name alone.
fn has_its_facts(e: &crate::Explanation) -> bool {
    use crate::RunStatus::{Completed, Failed, Queued, Running};
    let named =
        !e.reason.is_empty() && !e.code.is_empty() && e.function_code.as_deref() != Some("");
    let usable = |n: &crate::Next| {
        !n.operation.is_empty()
            && !n.effect.is_empty()
            && (n.operation != "RelabelRun" || offered(e, n))
            && (n.operation != "ForkRun" || forks(e, n))
    };
    if !named || !e.next.iter().all(usable) {
        return false;
    }
    match e.reason.as_str() {
        "waiting_for_claim" => {
            e.status == Queued
                && e.since.is_some()
                && e.queued_because.as_deref().is_some_and(|q| !q.is_empty())
                && e.leased_on_label.is_some()
        }
        "retry_delay" => {
            e.status == Queued
                && e.due_at.is_some()
                && e.attempt.is_some()
                && e.max_attempts.is_some()
                && e.error.is_some()
        }
        "sleeping" => e.status == Queued && e.due_at.is_some() && e.step.is_some(),
        "leased" => {
            e.status == Running
                && e.execution.is_some()
                && e.held_by.is_some()
                && e.lease_until.is_some()
        }
        "lease_lapsed" => {
            e.status == Running
                && e.lease_until.is_some()
                && e.claimable_at.is_some()
                && e.lost_leases.is_some()
                && e.max_lost_leases.is_some()
                && e.leased_on_label.is_some()
        }
        "completed" => e.status == Completed && e.ended_at.is_some() && e.execution.is_some(),
        "failed" => {
            e.status == Failed && e.ended_at.is_some() && e.error.is_some() && e.execution.is_some()
        }
        _ => true,
    }
}

/// A relabel as the engine offers it (D157): a write that moves a run waiting for a claim, or
/// whose lease lapsed, to its function's label, another valid one, only while no claim holds it;
/// its request decodes as a door decodes one, a field once, and holds nothing more.
fn offered(e: &crate::Explanation, n: &crate::Next) -> bool {
    let Some(code) = e.function_code.as_deref() else {
        return false;
    };
    // Whatever its reason, an ended run is not relabelled (`run_ended`).
    let reason = !matches!(
        e.reason.as_str(),
        "retry_delay" | "sleeping" | "leased" | "completed" | "failed"
    ) && !matches!(e.status, RunStatus::Completed | RunStatus::Failed);
    let label = (1..=MAX_FUNCTION_NAME_BYTES).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && code != e.code;
    let fields = object_keys(&n.request).is_some_and(|k| k == ["code", "if_unheld", "run_id"]);
    let request = serde_json::from_str::<RelabelRunRequest>(&n.request).ok();
    let wanted =
        request.is_some_and(|r| r.run_id == e.run_id.to_string() && r.code == code && r.if_unheld);
    reason && label && fields && wanted && n.scope == Scope::Write
}

/// A fork as the engine offers it (D161): a write that forks this run, failed, from the step
/// its error names, from 1 after `ironflowx.too_many_steps`, and else from a step in 1–1,001, on
/// the function's label; its request decodes as a door decodes one, a field once, and holds
/// nothing more. A reason of a later release on a failed run may offer one too.
fn forks(e: &crate::Explanation, n: &crate::Next) -> bool {
    let named = e.error.as_ref().and_then(|error| {
        if error.code.as_deref() == Some("ironflowx.too_many_steps") {
            Some(1)
        } else {
            error.step.as_ref().map(|s| s.position)
        }
    });
    let failed = e.status == RunStatus::Failed;
    let fields = object_keys(&n.request).is_some_and(|k| k == ["from_step", "run_id"]);
    let request = serde_json::from_str::<ForkRunRequest>(&n.request).ok();
    let wanted = request.is_some_and(|r| {
        r.run_id == e.run_id.to_string()
            && (1..=MAX_STEPS + 1).contains(&r.from_step)
            && named.is_none_or(|p| p == r.from_step)
    });
    failed && fields && wanted && n.scope == Scope::Write
}

/// A JSON object's keys, in order, its values skipped: a `Value` would read some keys as its own
/// markers, by the features `serde_json` has in the build.
fn object_keys(text: &str) -> Option<Vec<String>> {
    let object =
        serde_json::from_str::<std::collections::BTreeMap<String, serde::de::IgnoredAny>>(text)
            .ok()?;
    Some(object.into_keys().collect())
}

/// A reason is read as text, whatever it is: a later release adds reasons, and a client reads
/// an unknown one through its facts. One `has_its_facts` refuses, or with a `next` whose request
/// is not a JSON object, does not decode: it could not be acted on.
impl TryFrom<Explanation> for crate::Explanation {
    type Error = Undecodable;

    fn try_from(e: Explanation) -> Result<Self, Undecodable> {
        let time = |t: Option<WireTime>| t.map(read_time).transpose();
        let next = |n: Next| {
            Ok(crate::Next {
                operation: n.operation,
                request: n
                    .request
                    .filter(|r| object_keys(r).is_some())
                    .ok_or(Undecodable)?,
                scope: n.scope.parse().map_err(|_| Undecodable)?,
                effect: n.effect,
            })
        };
        let explained = Self {
            run_id: e.run_id.parse().map_err(|_| Undecodable)?,
            status: read_run_status(&e.status)?,
            reason: e.reason,
            code: e.code,
            since: time(e.since.into_option())?,
            queued_because: e.queued_because,
            function_code: e.function_code,
            leased_on_label: e.leased_on_label,
            due_at: time(e.due_at.into_option())?,
            step: e.step.into_option().map(|s| crate::StepRef {
                position: s.position,
                name: s.name,
            }),
            attempt: e.attempt,
            max_attempts: e.max_attempts,
            error: e.error.into_option().map(read_run_error),
            execution: e.execution,
            held_by: e
                .held_by
                .map(|by| by.parse().map_err(|_| Undecodable))
                .transpose()?,
            lease_until: time(e.lease_until.into_option())?,
            step_deadline: time(e.step_deadline.into_option())?,
            claimable_at: time(e.claimable_at.into_option())?,
            lost_leases: e.lost_leases,
            max_lost_leases: e.max_lost_leases,
            ended_at: time(e.ended_at.into_option())?,
            forked_from: e
                .forked_from
                .into_option()
                .map(TryInto::try_into)
                .transpose()?,
            deadline: time(e.deadline.into_option())?,
            next: e.next.into_iter().map(next).collect::<Result<_, _>>()?,
        };
        has_its_facts(&explained)
            .then_some(explained)
            .ok_or(Undecodable)
    }
}

impl TryFrom<RelabelRunRequest> for crate::RelabelRunRequest {
    type Error = OpError;

    fn try_from(r: RelabelRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            code: r.code,
            if_unheld: r.if_unheld,
        })
    }
}

impl TryFrom<crate::RelabelRunRequest> for RelabelRunRequest {
    type Error = OpError;

    fn try_from(r: crate::RelabelRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            run_id: r.run_id,
            code: r.code,
            if_unheld: r.if_unheld,
            ..Self::default()
        })
    }
}

impl From<crate::RelabelRunResponse> for RelabelRunResponse {
    fn from(a: crate::RelabelRunResponse) -> Self {
        Self {
            run: Some(Run::from(a.run)).into(),
            changed: a.changed,
            ..Self::default()
        }
    }
}

impl TryFrom<RelabelRunResponse> for crate::RelabelRunResponse {
    type Error = Undecodable;

    fn try_from(a: RelabelRunResponse) -> Result<Self, Undecodable> {
        Ok(Self {
            run: a.run.into_option().ok_or(Undecodable)?.try_into()?,
            changed: a.changed,
        })
    }
}

impl From<crate::RunJournal> for GetRunJournalResponse {
    fn from(a: crate::RunJournal) -> Self {
        Self {
            entries: a.entries.into_iter().map(JournalEntry::from).collect(),
            next: a.next,
            ..Self::default()
        }
    }
}

impl TryFrom<GetRunJournalResponse> for crate::RunJournal {
    type Error = Undecodable;

    fn try_from(a: GetRunJournalResponse) -> Result<Self, Undecodable> {
        let entries = a.entries.into_iter().map(TryInto::try_into);
        Ok(Self {
            entries: entries.collect::<Result<_, _>>()?,
            next: a.next,
        })
    }
}

impl From<crate::JournalEntry> for JournalEntry {
    fn from(e: crate::JournalEntry) -> Self {
        use crate::JournalKind as K;
        use journal_entry::Kind;
        let kind = match e.kind {
            K::ForkTo { run, step } => Kind::from(JournalForked {
                to: Some(ForkTarget {
                    run_id: run.to_string(),
                    ..Default::default()
                })
                .into(),
                step: Some(step),
                ..Default::default()
            }),
            K::ForkFrom {
                function,
                code,
                input,
                event_id,
                source,
                deadline,
            } => Kind::from(JournalForked {
                from: Some(source.into()).into(),
                function: Some(function),
                code: Some(code),
                input: input.map(stored_text),
                event_id: event_id.map(|id| id.to_string()),
                deadline: deadline.map(sent_time).into(),
                ..Default::default()
            }),
            K::Carried {
                position,
                name,
                once,
                input,
                output,
                error,
                origin,
            } => Kind::from(JournalCarried {
                position,
                name,
                once,
                input: input.map(stored_text),
                output: output.map(stored_text),
                error: error.map(run_error).into(),
                origin: origin.to_string(),
                ..Default::default()
            }),
            K::Created {
                function,
                code,
                input,
                event_id,
                deadline,
            } => Kind::from(JournalCreated {
                function,
                code,
                input: input.map(stored_text),
                event_id: event_id.map(|id| id.to_string()),
                deadline: deadline.map(sent_time).into(),
                ..JournalCreated::default()
            }),
            K::Claimed {
                execution,
                lease_until,
                lost_leases,
            } => Kind::from(JournalClaimed {
                execution,
                lease_until: Some(sent_time(lease_until)).into(),
                lost_lease: lost_leases.is_some(),
                lost_leases,
                ..JournalClaimed::default()
            }),
            K::Released { execution, due_at } => Kind::from(JournalReleased {
                execution,
                due_at: Some(sent_time(due_at)).into(),
                ..JournalReleased::default()
            }),
            K::Relabelled {
                from,
                to,
                execution,
            } => Kind::from(JournalRelabelled {
                from,
                to,
                execution,
                ..JournalRelabelled::default()
            }),
            K::StepBegan {
                execution,
                position,
                name,
                once,
                input,
                sleep_until,
                deadline,
            } => Kind::from(JournalStepBegan {
                execution,
                position,
                name,
                once,
                input: input.map(stored_text),
                sleep_until: sleep_until.map(sent_time).into(),
                deadline: deadline.map(sent_time).into(),
                ..JournalStepBegan::default()
            }),
            K::StepCompleted {
                execution,
                position,
                output,
            } => Kind::from(JournalStepCompleted {
                execution,
                position,
                output: Some(stored_text(output)),
                ..JournalStepCompleted::default()
            }),
            K::StepFailed {
                execution,
                position,
                error,
                attempt,
                due_at,
            } => Kind::from(JournalStepFailed {
                execution,
                position,
                error: Some(run_error(error)).into(),
                attempt,
                r#final: due_at.is_none(),
                due_at: due_at.map(sent_time).into(),
                ..JournalStepFailed::default()
            }),
            K::BodyFailed {
                execution,
                error,
                attempt,
                due_at,
            } => Kind::from(JournalBodyFailed {
                execution,
                error: Some(run_error(error)).into(),
                attempt,
                due_at: Some(sent_time(due_at)).into(),
                ..JournalBodyFailed::default()
            }),
            K::Completed { execution, output } => Kind::from(JournalCompleted {
                execution,
                output: Some(stored_text(output)),
                ..JournalCompleted::default()
            }),
            K::Failed {
                execution,
                error,
                lost_leases,
                body_failures,
            } => Kind::from(JournalFailed {
                execution,
                error: Some(run_error(error)).into(),
                lost_leases,
                body_failures: Some(body_failures),
                ..JournalFailed::default()
            }),
        };
        Self {
            number: e.number,
            at: Some(sent_time(e.at)).into(),
            by: e.by.to_string(),
            kind: Some(kind),
            ..Self::default()
        }
    }
}

/// Exactly one kind, with every field that kind always has, and the flags that repeat another
/// field agreeing with it.
impl TryFrom<JournalEntry> for crate::JournalEntry {
    type Error = Undecodable;

    fn try_from(e: JournalEntry) -> Result<Self, Undecodable> {
        use crate::JournalKind as K;
        use journal_entry::Kind;
        let time = |t: Option<WireTime>| read_time(t.ok_or(Undecodable)?);
        let error = |e: Option<RunError>| e.map(read_run_error).ok_or(Undecodable);
        let text = |t: Option<String>| t.map(String::into_bytes).ok_or(Undecodable);
        let kind = match e.kind.ok_or(Undecodable)? {
            Kind::Forked(f) => match (f.from.into_option(), f.to.into_option()) {
                (Some(source), None) if f.step.is_none() => {
                    one_origin(f.event_id.as_ref(), f.input.as_ref())?;
                    K::ForkFrom {
                        source: source.try_into()?,
                        function: f.function.ok_or(Undecodable)?,
                        code: f.code.ok_or(Undecodable)?,
                        input: f.input.map(String::into_bytes),
                        event_id: f
                            .event_id
                            .map(|s| s.parse().map_err(|_| Undecodable))
                            .transpose()?,
                        deadline: f.deadline.into_option().map(read_time).transpose()?,
                    }
                }
                (None, Some(target))
                    if f.input.is_none()
                        && f.event_id.is_none()
                        && f.function.is_none()
                        && f.code.is_none()
                        && f.deadline.as_option().is_none() =>
                {
                    K::ForkTo {
                        run: target.run_id.parse().map_err(|_| Undecodable)?,
                        step: read_fork_step(f.step.ok_or(Undecodable)?)?,
                    }
                }
                _ => return Err(Undecodable),
            },
            Kind::Carried(c) => {
                let error = c.error.into_option().map(read_run_error);
                if c.output.is_some() == error.is_some() {
                    return Err(Undecodable);
                }
                K::Carried {
                    position: c.position,
                    name: c.name,
                    once: c.once,
                    input: c.input.map(String::into_bytes),
                    output: c.output.map(String::into_bytes),
                    error,
                    origin: c.origin.parse().map_err(|_| Undecodable)?,
                }
            }
            Kind::Created(c) => {
                one_origin(c.event_id.as_ref(), c.input.as_ref())?;
                K::Created {
                    function: c.function,
                    code: c.code,
                    input: c.input.map(String::into_bytes),
                    event_id: c
                        .event_id
                        .map(|id| id.parse().map_err(|_| Undecodable))
                        .transpose()?,
                    deadline: c.deadline.into_option().map(read_time).transpose()?,
                }
            }
            Kind::Claimed(c) => {
                if c.lost_lease != c.lost_leases.is_some() {
                    return Err(Undecodable);
                }
                K::Claimed {
                    execution: c.execution,
                    lease_until: time(c.lease_until.into_option())?,
                    lost_leases: c.lost_leases,
                }
            }
            Kind::Released(r) => K::Released {
                execution: r.execution,
                due_at: time(r.due_at.into_option())?,
            },
            Kind::Relabelled(r) => K::Relabelled {
                from: r.from,
                to: r.to,
                execution: r.execution,
            },
            Kind::StepBegan(b) => K::StepBegan {
                execution: b.execution,
                position: b.position,
                name: b.name,
                once: b.once,
                input: b.input.map(String::into_bytes),
                sleep_until: b.sleep_until.into_option().map(read_time).transpose()?,
                deadline: b.deadline.into_option().map(read_time).transpose()?,
            },
            Kind::StepCompleted(c) => K::StepCompleted {
                execution: c.execution,
                position: c.position,
                output: text(c.output)?,
            },
            Kind::StepFailed(f) => {
                let due_at = f.due_at.into_option().map(read_time).transpose()?;
                if f.r#final == due_at.is_some() {
                    return Err(Undecodable);
                }
                K::StepFailed {
                    execution: f.execution,
                    position: f.position,
                    error: error(f.error.into_option())?,
                    attempt: f.attempt,
                    due_at,
                }
            }
            Kind::BodyFailed(f) => K::BodyFailed {
                execution: f.execution,
                error: error(f.error.into_option())?,
                attempt: f.attempt,
                due_at: time(f.due_at.into_option())?,
            },
            Kind::Completed(c) => K::Completed {
                execution: c.execution,
                output: text(c.output)?,
            },
            Kind::Failed(f) => K::Failed {
                execution: f.execution,
                error: error(f.error.into_option())?,
                lost_leases: f.lost_leases,
                body_failures: f.body_failures.ok_or(Undecodable)?,
            },
        };
        Ok(Self {
            number: e.number,
            at: time(e.at.into_option())?,
            by: e.by.parse().map_err(|_| Undecodable)?,
            kind,
        })
    }
}

impl TryFrom<ListRunsRequest> for crate::ListRunsRequest {
    type Error = OpError;

    fn try_from(r: ListRunsRequest) -> Result<Self, OpError> {
        let status = r.status.as_deref().map(|s| {
            read_run_status(s)
                .map_err(|_| invalid("a status is queued, running, completed or failed"))
        });
        Ok(Self {
            function: r.function,
            code: r.code,
            status: status.transpose()?,
            event_id: r.event_id,
            limit: read_limit(r.limit)?,
            cursor: r.cursor,
        })
    }
}

impl TryFrom<crate::ListRunsRequest> for ListRunsRequest {
    type Error = OpError;

    fn try_from(r: crate::ListRunsRequest) -> Result<Self, OpError> {
        Ok(Self {
            function: r.function,
            code: r.code,
            status: r.status.map(|s| run_status(s).to_owned()),
            event_id: r.event_id,
            limit: r.limit.map(NonZeroU32::get),
            cursor: r.cursor,
            ..Self::default()
        })
    }
}

impl From<crate::RunPage> for ListRunsResponse {
    fn from(a: crate::RunPage) -> Self {
        Self {
            runs: a.runs.into_iter().map(RunSummary::from).collect(),
            next: a.next,
            ..Self::default()
        }
    }
}

impl TryFrom<ListRunsResponse> for crate::RunPage {
    type Error = Undecodable;

    fn try_from(a: ListRunsResponse) -> Result<Self, Undecodable> {
        let runs = a.runs.into_iter().map(TryInto::try_into);
        Ok(Self {
            runs: runs.collect::<Result<_, _>>()?,
            next: a.next,
        })
    }
}

impl From<crate::RunSummary> for RunSummary {
    fn from(r: crate::RunSummary) -> Self {
        Self {
            run_id: r.run_id.to_string(),
            function: r.function,
            code: r.code,
            status: run_status(r.status).to_owned(),
            event_id: r.event_id.map(|id| id.to_string()),
            created_at: Some(sent_time(r.created_at)).into(),
            created_by: r.created_by.to_string(),
            due_at: r.due_at.map(sent_time).into(),
            execution: r.execution,
            lease_until: r.lease_until.map(sent_time).into(),
            steps: r.steps,
            step: r.step,
            lost_leases: r.lost_leases,
            error: r.error.map(listed_error).into(),
            ended_at: r.ended_at.map(sent_time).into(),
            body_failures: r.body_failures,
            ..Self::default()
        }
    }
}

impl TryFrom<RunSummary> for crate::RunSummary {
    type Error = Undecodable;

    fn try_from(r: RunSummary) -> Result<Self, Undecodable> {
        let time = |t: Option<WireTime>| t.map(read_time).transpose();
        Ok(Self {
            run_id: r.run_id.parse().map_err(|_| Undecodable)?,
            function: r.function,
            code: r.code,
            status: read_run_status(&r.status)?,
            event_id: r
                .event_id
                .map(|id| id.parse().map_err(|_| Undecodable))
                .transpose()?,
            created_at: read_time(r.created_at.into_option().ok_or(Undecodable)?)?,
            created_by: r.created_by.parse().map_err(|_| Undecodable)?,
            due_at: time(r.due_at.into_option())?,
            execution: r.execution,
            lease_until: time(r.lease_until.into_option())?,
            steps: r.steps,
            step: r.step,
            lost_leases: r.lost_leases,
            error: r.error.into_option().map(read_listed_error),
            ended_at: time(r.ended_at.into_option())?,
            body_failures: r.body_failures,
        })
    }
}

impl From<crate::Run> for Run {
    fn from(r: crate::Run) -> Self {
        Self {
            forked_from: r.forked_from.map(Into::into).into(),
            run_id: r.run_id.to_string(),
            function: r.function,
            code: r.code,
            status: run_status(r.status).to_owned(),
            input: r.input.map(stored_text),
            created_at: Some(sent_time(r.created_at)).into(),
            created_by: r.created_by.to_string(),
            due_at: r.due_at.map(sent_time).into(),
            execution: r.execution,
            lease_until: r.lease_until.map(sent_time).into(),
            steps: r.steps,
            step: r.step,
            output: r.output.map(stored_text),
            ended_at: r.ended_at.map(sent_time).into(),
            event_id: r.event_id.map(|id| id.to_string()),
            lost_leases: r.lost_leases,
            body_failures: r.body_failures,
            error: r.error.map(run_error).into(),
            deadline: r.deadline.map(sent_time).into(),
            step_deadline: r.step_deadline.map(sent_time).into(),
            journal_length: r.journal_length,
            ..Self::default()
        }
    }
}

/// A run was created by an event or with an input: it carries exactly one of the two.
fn one_origin<E, I>(event: Option<&E>, input: Option<&I>) -> Result<(), Undecodable> {
    if event.is_some() == input.is_some() {
        return Err(Undecodable);
    }
    Ok(())
}

/// It names its event or carries its input, not both and not neither.
impl TryFrom<Run> for crate::Run {
    type Error = Undecodable;

    fn try_from(r: Run) -> Result<Self, Undecodable> {
        let forked_from = r
            .forked_from
            .into_option()
            .map(TryInto::try_into)
            .transpose()?;
        let time = |t: Option<WireTime>| t.map(read_time).transpose();
        one_origin(r.event_id.as_ref(), r.input.as_ref())?;
        Ok(Self {
            forked_from,
            run_id: r.run_id.parse().map_err(|_| Undecodable)?,
            function: r.function,
            code: r.code,
            status: read_run_status(&r.status)?,
            input: r.input.map(String::into_bytes),
            created_at: read_time(r.created_at.into_option().ok_or(Undecodable)?)?,
            created_by: r.created_by.parse().map_err(|_| Undecodable)?,
            due_at: time(r.due_at.into_option())?,
            execution: r.execution,
            lease_until: time(r.lease_until.into_option())?,
            steps: r.steps,
            step: r.step,
            lost_leases: r.lost_leases,
            body_failures: r.body_failures,
            output: r.output.map(String::into_bytes),
            error: r.error.into_option().map(read_run_error),
            ended_at: time(r.ended_at.into_option())?,
            event_id: r
                .event_id
                .map(|id| id.parse().map_err(|_| Undecodable))
                .transpose()?,
            deadline: time(r.deadline.into_option())?,
            step_deadline: time(r.step_deadline.into_option())?,
            journal_length: r.journal_length,
        })
    }
}

impl TryFrom<ClaimRunRequest> for crate::ClaimRunRequest {
    type Error = OpError;

    fn try_from(r: ClaimRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            functions: r.functions,
            lease_seconds: r.lease_seconds,
            wait_seconds: r.wait_seconds,
        })
    }
}

impl TryFrom<crate::ClaimRunRequest> for ClaimRunRequest {
    type Error = OpError;

    fn try_from(r: crate::ClaimRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            functions: r.functions,
            lease_seconds: r.lease_seconds,
            wait_seconds: r.wait_seconds,
            ..Self::default()
        })
    }
}

impl From<Option<crate::Claim>> for ClaimRunResponse {
    fn from(a: Option<crate::Claim>) -> Self {
        Self {
            claim: a.map(Claim::from).into(),
            ..Self::default()
        }
    }
}

impl TryFrom<ClaimRunResponse> for Option<crate::Claim> {
    type Error = Undecodable;

    fn try_from(a: ClaimRunResponse) -> Result<Self, Undecodable> {
        a.claim.into_option().map(TryInto::try_into).transpose()
    }
}

impl From<crate::Claim> for Claim {
    fn from(c: crate::Claim) -> Self {
        Self {
            lease: c.lease.to_string(),
            run_id: c.lease.run.to_string(),
            function: c.function,
            code: c.code,
            execution: c.lease.execution,
            input: c.input.map(stored_text),
            lease_until: Some(sent_time(c.lease_until)).into(),
            renew_after_seconds: c.renew_after_seconds,
            event: c.event.map(Event::from).into(),
            ..Self::default()
        }
    }
}

/// The lease, the run ID and the execution number agree, and it carries the run's event or its
/// input, not both and not neither.
impl TryFrom<Claim> for crate::Claim {
    type Error = Undecodable;

    fn try_from(c: Claim) -> Result<Self, Undecodable> {
        let lease: ironflowx_core::Lease = c.lease.parse().map_err(|_| Undecodable)?;
        if lease.run.to_string() != c.run_id || lease.execution != c.execution {
            return Err(Undecodable);
        }
        one_origin(c.event.as_option(), c.input.as_ref())?;
        Ok(Self {
            lease,
            function: c.function,
            code: c.code,
            input: c.input.map(String::into_bytes),
            lease_until: read_time(c.lease_until.into_option().ok_or(Undecodable)?)?,
            renew_after_seconds: c.renew_after_seconds,
            event: c.event.into_option().map(TryInto::try_into).transpose()?,
        })
    }
}

impl TryFrom<BeginStepRequest> for crate::BeginStepRequest {
    type Error = OpError;

    fn try_from(r: BeginStepRequest) -> Result<Self, OpError> {
        use begin_step_request::Sleep;
        let (sleep_seconds, sleep_until) = match r.sleep {
            None => (None, None),
            Some(Sleep::SleepSeconds(seconds)) => (Some(seconds), None),
            Some(Sleep::SleepUntil(until)) => {
                (None, Some(read_time(*until).map_err(|_| no_time())?))
            }
        };
        Ok(Self {
            lease: r.lease,
            position: r.position,
            name: r.name,
            once: r.once,
            input: r.input.map(String::into_bytes),
            sleep_seconds,
            sleep_until,
            timeout_seconds: r.timeout_seconds,
        })
    }
}

impl TryFrom<crate::BeginStepRequest> for BeginStepRequest {
    type Error = OpError;

    fn try_from(r: crate::BeginStepRequest) -> Result<Self, OpError> {
        use begin_step_request::Sleep;
        Ok(Self {
            lease: r.lease,
            position: r.position,
            name: r.name,
            once: r.once,
            input: json_text(r.input, "a step input is not UTF-8")?,
            sleep: match (r.sleep_seconds, r.sleep_until) {
                (None, None) => None,
                (Some(seconds), None) => Some(Sleep::SleepSeconds(seconds)),
                (None, Some(until)) => Some(Sleep::SleepUntil(Box::new(sent_exactly(until)?))),
                // The wire holds one: refused as the engine refuses both.
                (Some(_), Some(_)) => {
                    return Err(OpError {
                        reason: Some("sleep_out_of_range".to_owned()),
                        ..invalid("a sleep is sleep_seconds or sleep_until, not both")
                    });
                }
            },
            timeout_seconds: r.timeout_seconds,
            ..Self::default()
        })
    }
}

impl From<crate::BeginStepResponse> for BeginStepResponse {
    fn from(a: crate::BeginStepResponse) -> Self {
        use begin_step_response::Answer;
        let answer = match a {
            crate::BeginStepResponse::Run {
                attempt,
                timeout_at,
            } => Answer::from(StepRun {
                attempt,
                timeout_at: timeout_at.map(sent_time).into(),
                ..StepRun::default()
            }),
            crate::BeginStepResponse::Completed { output } => Answer::from(completed(output)),
            crate::BeginStepResponse::Failed { error } => Answer::from(failed(error)),
            crate::BeginStepResponse::Ended(end) => Answer::from(ended(end)),
            crate::BeginStepResponse::Sleeping { due_at } => Answer::from(Sleeping {
                due_at: Some(sent_time(due_at)).into(),
                ..Sleeping::default()
            }),
        };
        Self {
            answer: Some(answer),
            ..Self::default()
        }
    }
}

impl TryFrom<BeginStepResponse> for crate::BeginStepResponse {
    type Error = Undecodable;

    fn try_from(a: BeginStepResponse) -> Result<Self, Undecodable> {
        use begin_step_response::Answer;
        Ok(match a.answer.ok_or(Undecodable)? {
            Answer::Run(run) => Self::Run {
                attempt: run.attempt,
                timeout_at: run.timeout_at.into_option().map(read_time).transpose()?,
            },
            Answer::Completed(c) => Self::Completed {
                output: read_completed(*c)?,
            },
            Answer::Failed(f) => Self::Failed {
                error: read_failed(*f)?,
            },
            Answer::Ended(e) => Self::Ended(read_ended(*e)?),
            Answer::Sleeping(s) => Self::Sleeping {
                due_at: read_time(s.due_at.into_option().ok_or(Undecodable)?)?,
            },
        })
    }
}

impl TryFrom<CompleteStepRequest> for crate::CompleteStepRequest {
    type Error = OpError;

    fn try_from(r: CompleteStepRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            position: r.position,
            output: r.output.map(String::into_bytes),
        })
    }
}

impl TryFrom<crate::CompleteStepRequest> for CompleteStepRequest {
    type Error = OpError;

    fn try_from(r: crate::CompleteStepRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            position: r.position,
            output: json_text(r.output, "a step output is not UTF-8")?,
            ..Self::default()
        })
    }
}

impl From<crate::CompleteStepResponse> for CompleteStepResponse {
    fn from(a: crate::CompleteStepResponse) -> Self {
        use complete_step_response::Answer;
        let answer = match a {
            crate::CompleteStepResponse::Completed { output } => Answer::from(completed(output)),
            crate::CompleteStepResponse::Failed { error } => Answer::from(failed(error)),
        };
        Self {
            answer: Some(answer),
            ..Self::default()
        }
    }
}

impl TryFrom<CompleteStepResponse> for crate::CompleteStepResponse {
    type Error = Undecodable;

    fn try_from(a: CompleteStepResponse) -> Result<Self, Undecodable> {
        use complete_step_response::Answer;
        Ok(match a.answer.ok_or(Undecodable)? {
            Answer::Completed(c) => Self::Completed {
                output: read_completed(*c)?,
            },
            Answer::Failed(f) => Self::Failed {
                error: read_failed(*f)?,
            },
        })
    }
}

impl TryFrom<CompleteRunRequest> for crate::CompleteRunRequest {
    type Error = OpError;

    fn try_from(r: CompleteRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            steps: r.steps,
            output: r.output.map(String::into_bytes),
        })
    }
}

impl TryFrom<crate::CompleteRunRequest> for CompleteRunRequest {
    type Error = OpError;

    fn try_from(r: crate::CompleteRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            steps: r.steps,
            output: json_text(r.output, "a run output is not UTF-8")?,
            ..Self::default()
        })
    }
}

impl From<crate::RunEnd> for CompleteRunResponse {
    fn from(a: crate::RunEnd) -> Self {
        Self {
            ended: Some(ended(a)).into(),
            ..Self::default()
        }
    }
}

impl TryFrom<CompleteRunResponse> for crate::RunEnd {
    type Error = Undecodable;

    fn try_from(a: CompleteRunResponse) -> Result<Self, Undecodable> {
        read_ended(a.ended.into_option().ok_or(Undecodable)?)
    }
}

impl TryFrom<FailStepRequest> for crate::FailStepRequest {
    type Error = OpError;

    fn try_from(r: FailStepRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            position: r.position,
            code: r.code,
            message: r.message,
            final_failure: r.r#final,
            retry_after_seconds: r.retry_after_seconds,
        })
    }
}

impl TryFrom<crate::FailStepRequest> for FailStepRequest {
    type Error = OpError;

    fn try_from(r: crate::FailStepRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            position: r.position,
            code: r.code,
            message: r.message,
            r#final: r.final_failure,
            retry_after_seconds: r.retry_after_seconds,
            ..Self::default()
        })
    }
}

impl TryFrom<FailRunRequest> for crate::FailRunRequest {
    type Error = OpError;

    fn try_from(r: FailRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            failed_step: r.failed_step,
            code: r.code,
            message: r.message,
            final_failure: r.r#final,
            retry_after_seconds: r.retry_after_seconds,
        })
    }
}

impl TryFrom<crate::FailRunRequest> for FailRunRequest {
    type Error = OpError;

    fn try_from(r: crate::FailRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            failed_step: r.failed_step,
            code: r.code,
            message: r.message,
            r#final: r.final_failure,
            retry_after_seconds: r.retry_after_seconds,
            ..Self::default()
        })
    }
}

impl From<crate::FailStepResponse> for FailStepResponse {
    fn from(a: crate::FailStepResponse) -> Self {
        use fail_step_response::Answer;
        let answer = match a {
            crate::FailStepResponse::Retry { due_at } => Answer::from(retry(due_at)),
            crate::FailStepResponse::Completed { output } => Answer::from(completed(output)),
            crate::FailStepResponse::Failed { error } => Answer::from(failed(error)),
        };
        Self {
            answer: Some(answer),
            ..Self::default()
        }
    }
}

impl TryFrom<FailStepResponse> for crate::FailStepResponse {
    type Error = Undecodable;

    fn try_from(a: FailStepResponse) -> Result<Self, Undecodable> {
        use fail_step_response::Answer;
        Ok(match a.answer.ok_or(Undecodable)? {
            Answer::Retry(r) => Self::Retry {
                due_at: read_retry(*r)?,
            },
            Answer::Completed(c) => Self::Completed {
                output: read_completed(*c)?,
            },
            Answer::Failed(f) => Self::Failed {
                error: read_failed(*f)?,
            },
        })
    }
}

impl From<crate::FailRunResponse> for FailRunResponse {
    fn from(a: crate::FailRunResponse) -> Self {
        use fail_run_response::Answer;
        let answer = match a {
            crate::FailRunResponse::Retry { due_at } => Answer::from(retry(due_at)),
            crate::FailRunResponse::Ended(end) => Answer::from(ended(end)),
        };
        Self {
            answer: Some(answer),
            ..Self::default()
        }
    }
}

impl TryFrom<FailRunResponse> for crate::FailRunResponse {
    type Error = Undecodable;

    fn try_from(a: FailRunResponse) -> Result<Self, Undecodable> {
        use fail_run_response::Answer;
        Ok(match a.answer.ok_or(Undecodable)? {
            Answer::Retry(r) => Self::Retry {
                due_at: read_retry(*r)?,
            },
            Answer::Ended(e) => Self::Ended(read_ended(*e)?),
        })
    }
}

fn retry(due_at: Timestamp) -> Retry {
    Retry {
        due_at: Some(sent_time(due_at)).into(),
        ..Retry::default()
    }
}

fn read_retry(r: Retry) -> Result<Timestamp, Undecodable> {
    read_time(r.due_at.into_option().ok_or(Undecodable)?)
}

impl TryFrom<HeartbeatRequest> for crate::HeartbeatRequest {
    type Error = OpError;

    fn try_from(r: HeartbeatRequest) -> Result<Self, OpError> {
        Ok(Self { leases: r.leases })
    }
}

impl TryFrom<crate::HeartbeatRequest> for HeartbeatRequest {
    type Error = OpError;

    fn try_from(r: crate::HeartbeatRequest) -> Result<Self, OpError> {
        Ok(Self {
            leases: r.leases,
            ..Self::default()
        })
    }
}

impl From<crate::HeartbeatResponse> for HeartbeatResponse {
    fn from(a: crate::HeartbeatResponse) -> Self {
        let result = |result: Result<Timestamp, OpError>| HeartbeatResult {
            result: match result {
                Ok(t) => Renewed {
                    lease_until: Some(sent_time(t)).into(),
                    ..Renewed::default()
                }
                .into(),
                Err(e) => ErrorInfo::from(&e).into(),
            },
            ..HeartbeatResult::default()
        };
        Self {
            results: a.results.into_iter().map(result).collect(),
            ..Self::default()
        }
    }
}

impl TryFrom<HeartbeatResponse> for crate::HeartbeatResponse {
    type Error = Undecodable;

    fn try_from(a: HeartbeatResponse) -> Result<Self, Undecodable> {
        let result = |result: HeartbeatResult| match result.result.ok_or(Undecodable)? {
            heartbeat_result::Result::Renewed(r) => {
                let t = r.lease_until.into_option().ok_or(Undecodable)?;
                Ok(Ok(read_time(t)?))
            }
            heartbeat_result::Result::Error(e) => Ok(Err((*e).try_into()?)),
        };
        let results = a.results.into_iter().map(result);
        Ok(Self {
            results: results.collect::<Result<_, _>>()?,
        })
    }
}

impl TryFrom<ReleaseRunRequest> for crate::ReleaseRunRequest {
    type Error = OpError;

    fn try_from(r: ReleaseRunRequest) -> Result<Self, OpError> {
        Ok(Self { lease: r.lease })
    }
}

impl TryFrom<crate::ReleaseRunRequest> for ReleaseRunRequest {
    type Error = OpError;

    fn try_from(r: crate::ReleaseRunRequest) -> Result<Self, OpError> {
        Ok(Self {
            lease: r.lease,
            ..Self::default()
        })
    }
}

impl From<Timestamp> for ReleaseRunResponse {
    fn from(due_at: Timestamp) -> Self {
        Self {
            due_at: Some(sent_time(due_at)).into(),
            ..Self::default()
        }
    }
}

impl TryFrom<ReleaseRunResponse> for Timestamp {
    type Error = Undecodable;

    fn try_from(a: ReleaseRunResponse) -> Result<Self, Undecodable> {
        read_time(a.due_at.into_option().ok_or(Undecodable)?)
    }
}

fn completed(output: Vec<u8>) -> StepCompleted {
    StepCompleted {
        output: Some(stored_text(output)),
        ..StepCompleted::default()
    }
}

fn read_completed(c: StepCompleted) -> Result<Vec<u8>, Undecodable> {
    c.output.map(String::into_bytes).ok_or(Undecodable)
}

fn run_error(e: crate::RunError) -> RunError {
    RunError {
        code: e.code,
        message: e.message,
        step: e
            .step
            .map(|s| StepRef {
                position: s.position,
                name: s.name,
                ..StepRef::default()
            })
            .into(),
        ..RunError::default()
    }
}

fn read_run_error(e: RunError) -> crate::RunError {
    crate::RunError {
        code: e.code,
        message: e.message,
        step: e.step.into_option().map(|s| crate::StepRef {
            position: s.position,
            name: s.name,
        }),
    }
}

fn listed_error(e: crate::ListedError) -> ListedError {
    ListedError {
        code: e.code,
        step: e
            .step
            .map(|s| StepRef {
                position: s.position,
                name: s.name,
                ..StepRef::default()
            })
            .into(),
        ..ListedError::default()
    }
}

fn read_listed_error(e: ListedError) -> crate::ListedError {
    crate::ListedError {
        code: e.code,
        step: e.step.into_option().map(|s| crate::StepRef {
            position: s.position,
            name: s.name,
        }),
    }
}

fn failed(error: crate::RunError) -> StepFailed {
    StepFailed {
        error: Some(run_error(error)).into(),
        ..StepFailed::default()
    }
}

fn read_failed(f: StepFailed) -> Result<crate::RunError, Undecodable> {
    f.error.into_option().map(read_run_error).ok_or(Undecodable)
}

fn ended(end: crate::RunEnd) -> Ended {
    Ended {
        run: Some(RunEnd {
            run_id: end.run_id.to_string(),
            status: run_status(end.status).to_owned(),
            error: end.error.map(run_error).into(),
            ..RunEnd::default()
        })
        .into(),
        ..Ended::default()
    }
}

fn read_ended(e: Ended) -> Result<crate::RunEnd, Undecodable> {
    let run = e.run.into_option().ok_or(Undecodable)?;
    Ok(crate::RunEnd {
        run_id: run.run_id.parse().map_err(|_| Undecodable)?,
        status: match read_run_status(&run.status)? {
            status @ (RunStatus::Completed | RunStatus::Failed) => status,
            RunStatus::Queued | RunStatus::Running => return Err(Undecodable),
        },
        error: run.error.into_option().map(read_run_error),
    })
}

/// JSON text to send: bytes that are not UTF-8 are no JSON, and the wire does not carry them.
fn json_text(bytes: Option<Vec<u8>>, refused: &str) -> Result<Option<String>, OpError> {
    let text = bytes.map(String::from_utf8).transpose();
    text.map_err(|_| invalid(refused))
}

/// JSON text the engine stored, which execution rules checked as event data is (LED-5).
fn stored_text(bytes: Vec<u8>) -> String {
    // Not `expect`, which prints the bytes.
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => panic!("a stored JSON value is not UTF-8 (LED-5)"),
    }
}

const RUN_STATUSES: [RunStatus; 4] = [
    RunStatus::Queued,
    RunStatus::Running,
    RunStatus::Completed,
    RunStatus::Failed,
];

const fn run_status(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
    }
}

fn read_run_status(text: &str) -> Result<RunStatus, Undecodable> {
    RUN_STATUSES
        .into_iter()
        .find(|s| run_status(*s) == text)
        .ok_or(Undecodable)
}

/// What the wire cannot carry.
fn invalid(message: &str) -> OpError {
    OpError {
        reason: None,
        kind: ErrorKind::Invalid,
        message: message.to_owned(),
        hint: None,
    }
}

/// A content type that is not one listed (D138): not echoed, since nothing bounds its length.
fn unknown_content_type() -> OpError {
    OpError {
        reason: Some("content_type_unknown".to_owned()),
        hint: Some(format!(
            "omit content_type for JSON data, or send {}",
            ContentType::EventStream
        )),
        ..invalid("unknown content type")
    }
}

fn no_time() -> OpError {
    invalid("a time is in whole milliseconds and in years 0001 to 9999")
}

fn read_limit(limit: Option<u32>) -> Result<Option<NonZeroU32>, OpError> {
    let limit = limit.map(|l| NonZeroU32::new(l).ok_or_else(|| invalid("a limit is at least 1")));
    limit.transpose()
}

fn sent_scopes(scopes: &BTreeSet<Scope>) -> Vec<String> {
    scopes.iter().map(ToString::to_string).collect()
}

fn read_scopes(scopes: &[String]) -> Result<BTreeSet<Scope>, ParseError> {
    scopes.iter().map(|s| s.parse()).collect()
}

/// A creator on the wire: a key's bare ID, as since 0.2, or an embedder's `embedder:<name>`
/// (D121).
fn sent_creator(by: &Emitter) -> String {
    by.key_id()
        .map_or_else(|| by.to_string(), |id| id.to_string())
}

fn read_creator(text: &str) -> Result<Emitter, Undecodable> {
    match text.parse::<KeyId>() {
        Ok(id) => Ok(id.into()),
        Err(_) if text.starts_with("embedder:") => text.parse().map_err(|_| Undecodable),
        Err(_) => Err(Undecodable),
    }
}

const ORIGINS: [KeyOrigin; 4] = [
    KeyOrigin::Minted,
    KeyOrigin::Seed,
    KeyOrigin::Recovered,
    KeyOrigin::Created,
];

const fn origin(origin: KeyOrigin) -> &'static str {
    match origin {
        KeyOrigin::Minted => "minted",
        KeyOrigin::Seed => "seed",
        KeyOrigin::Recovered => "recovered",
        KeyOrigin::Created => "created",
    }
}

const STATUSES: [KeyStatus; 3] = [KeyStatus::Active, KeyStatus::Expired, KeyStatus::Revoked];

const fn status(status: KeyStatus) -> &'static str {
    match status {
        KeyStatus::Active => "active",
        KeyStatus::Expired => "expired",
        KeyStatus::Revoked => "revoked",
    }
}

/// An address is split at its first `/`, so it prints back as it was sent (D75).
fn address(text: &str) -> Result<Address, Undecodable> {
    let (project, environment) = text.split_once('/').ok_or(Undecodable)?;
    Ok(Address::new(project, environment))
}

/// 0001-01-01T00:00:00Z and 9999-12-31T23:59:59.999Z, the times the wire carries.
const FIRST_MILLIS: i64 = -62_135_596_800_000;
const LAST_MILLIS: i64 = 253_402_300_799_999;

/// A stored time as the wire carries it: one outside its years as the nearer bound (D76).
fn sent_time(at: Timestamp) -> WireTime {
    let millis = at.as_millis().clamp(FIRST_MILLIS, LAST_MILLIS);
    WireTime {
        seconds: millis.div_euclid(1_000),
        // Below 1e9, so it fits.
        nanos: (millis.rem_euclid(1_000) * 1_000_000) as i32,
        ..WireTime::default()
    }
}

/// `at` to send in a request: a time the wire cannot hold is refused, not clamped to one it can,
/// which would be a time nobody asked for.
fn sent_exactly(at: Timestamp) -> Result<WireTime, OpError> {
    let sent = sent_time(at);
    match read_time(sent.clone()) {
        Ok(read) if read == at => Ok(sent),
        _ => Err(no_time()),
    }
}

fn read_time(at: WireTime) -> Result<Timestamp, Undecodable> {
    let millis = i64::from(at.nanos) / 1_000_000;
    if !(0..1_000).contains(&millis) || i64::from(at.nanos) != millis * 1_000_000 {
        return Err(Undecodable);
    }
    let millis = at
        .seconds
        .checked_mul(1_000)
        .and_then(|s| s.checked_add(millis))
        .filter(|t| (FIRST_MILLIS..=LAST_MILLIS).contains(t))
        .ok_or(Undecodable)?;
    Ok(Timestamp::from_millis(millis))
}

/// Every kind (architecture.md, Errors).
const KINDS: [ErrorKind; 9] = [
    ErrorKind::Invalid,
    ErrorKind::NotFound,
    ErrorKind::Unknown,
    ErrorKind::Unavailable,
    ErrorKind::Unauthenticated,
    ErrorKind::PermissionDenied,
    ErrorKind::ResourceExhausted,
    ErrorKind::Internal,
    ErrorKind::Conflict,
];

#[cfg(feature = "server")]
const fn connect_code(kind: ErrorKind) -> ErrorCode {
    match kind {
        ErrorKind::Invalid => ErrorCode::InvalidArgument,
        ErrorKind::NotFound => ErrorCode::NotFound,
        ErrorKind::Unknown => ErrorCode::Unknown,
        ErrorKind::Unavailable => ErrorCode::Unavailable,
        ErrorKind::Unauthenticated => ErrorCode::Unauthenticated,
        ErrorKind::PermissionDenied => ErrorCode::PermissionDenied,
        ErrorKind::ResourceExhausted => ErrorCode::ResourceExhausted,
        ErrorKind::Internal => ErrorCode::Internal,
        ErrorKind::Conflict => ErrorCode::FailedPrecondition,
    }
}

impl From<&OpError> for ErrorInfo {
    fn from(e: &OpError) -> Self {
        Self {
            kind: e.kind.as_str().to_owned(),
            message: e.message.clone(),
            hint: e.hint.clone(),
            reason: e.reason.clone(),
            ..Self::default()
        }
    }
}

impl TryFrom<ErrorInfo> for OpError {
    type Error = Undecodable;

    fn try_from(info: ErrorInfo) -> Result<Self, Undecodable> {
        let of_text = |k: &ErrorKind| k.as_str() == info.kind;
        Ok(Self {
            kind: KINDS.into_iter().find(of_text).ok_or(Undecodable)?,
            message: info.message,
            hint: info.hint,
            reason: info.reason,
        })
    }
}

/// The error a door answers: the kind's code, the message, and [`ErrorInfo`] as a detail.
#[cfg(feature = "server")]
pub fn connect_error(e: &OpError) -> ConnectError {
    ConnectError::new(connect_code(e.kind), e.message.clone())
        .with_detail(ErrorDetail::from_message(ERROR_INFO, &ErrorInfo::from(e)))
}

/// The error the engine answered, if the answer carries one: a proxy's, or the library's own,
/// carries none.
pub fn op_error(e: &ConnectError) -> Option<OpError> {
    // gRPC prefixes the name with a host, Connect does not.
    let name = |url: &str| url.rsplit('/').next() == Some(ERROR_INFO);
    let detail = e.details.iter().find(|d| name(&d.type_url))?;
    let value = detail.value.as_ref()?;
    let bytes = STANDARD_NO_PAD
        .decode(value)
        .or_else(|_| STANDARD.decode(value))
        .ok()?;
    ErrorInfo::decode_from_slice(&bytes).ok()?.try_into().ok()
}
