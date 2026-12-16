//! The Ironflow X Operations interface and its request and answer types.
//!
//! Types, a trait and each operation's required scope (D37), RPC name and whether it changes
//! state. An event's defaults and checks belong to event rules (D1), a key's to the engine,
//! credentials and the control plane; the size limits they check are in [`limits`] (D120).
//! Every request type implements [`Default`] for construction. Supply any required fields
//! before sending the request.
//! No operation takes an environment: it runs on the one its key is bound to (LED-7).
//!
//! Features, none on by default: `client` is the proto client, [`Operations`] over the network, and
//! `client-tls` adds `https` URLs to it; `wire` is the generated messages of the proto in `proto/`,
//! their mapping to the types here, and the compiled proto; `server` adds the generated service
//! traits a door implements. `wire` and `server` expose types of `buffa` and `connectrpc`, which
//! are 0.x, and follow their versions.

#[cfg(feature = "client")]
mod client;
#[cfg(feature = "wire")]
pub mod wire;
#[cfg(all(feature = "client", not(feature = "wire")))]
mod wire;

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::num::NonZeroU32;
use std::panic::{RefUnwindSafe, UnwindSafe};

use std::collections::BTreeSet;

use ironflowx_core::{
    Address, ContentType, Emitter, EnvRef, ErrorKind, EventId, KeyId, KeyOrigin, Lease, ProjectId,
    RunId, Scope, Secret, Timestamp,
};

#[cfg(feature = "client")]
pub use client::{Client, InvalidUrl};

/// The size limits of what a request sends, so a client sizes it before sending (D120).
pub use ironflowx_core::limits;

/// Everything a client can do. Every caller, in process or remote, goes through this trait, and
/// a call is answered only for the key it carries (D36). Callers are generic over it; there is
/// no `dyn` use.
pub trait Operations: Send + Sync {
    /// Emits one event.
    fn emit(
        &self,
        cx: &Call,
        req: EmitRequest,
    ) -> impl Future<Output = Result<EmitResponse, OpError>> + Send;

    /// Emits a batch; the answer holds one result per input item, in input order.
    fn emit_batch(
        &self,
        cx: &Call,
        req: EmitBatchRequest,
    ) -> impl Future<Output = Result<EmitBatchResponse, OpError>> + Send;

    /// Reads one event by ID or idempotency key.
    fn get_event(
        &self,
        cx: &Call,
        req: GetEventRequest,
    ) -> impl Future<Output = Result<Event, OpError>> + Send;

    /// Lists a page of events, newest first, optionally by exact name.
    fn list_events(
        &self,
        cx: &Call,
        req: ListEventsRequest,
    ) -> impl Future<Output = Result<EventPage, OpError>> + Send;

    /// The calling key, as it sees itself.
    fn whoami(
        &self,
        cx: &Call,
        req: WhoamiRequest,
    ) -> impl Future<Output = Result<Whoami, OpError>> + Send;

    /// Lists the environments the calling key reaches: only its own.
    fn list_environments(
        &self,
        cx: &Call,
        req: ListEnvironmentsRequest,
    ) -> impl Future<Output = Result<Vec<Environment>, OpError>> + Send;

    /// Creates a key in the calling key's environment; the answer holds its secret, once.
    fn create_key(
        &self,
        cx: &Call,
        req: CreateKeyRequest,
    ) -> impl Future<Output = Result<CreatedKey, OpError>> + Send;

    /// Lists a page of the calling key's environment's keys, newest first, never a secret.
    fn list_keys(
        &self,
        cx: &Call,
        req: ListKeysRequest,
    ) -> impl Future<Output = Result<KeyPage, OpError>> + Send;

    /// Revokes a key of the calling key's environment; revoking a revoked key succeeds.
    fn revoke_key(
        &self,
        cx: &Call,
        req: RevokeKeyRequest,
    ) -> impl Future<Output = Result<(), OpError>> + Send;

    /// Puts a function's definition, replacing the whole of one of its name.
    fn put_function(
        &self,
        cx: &Call,
        req: PutFunctionRequest,
    ) -> impl Future<Output = Result<PutFunctionResponse, OpError>> + Send;

    /// Reads one function by name.
    fn get_function(
        &self,
        cx: &Call,
        req: GetFunctionRequest,
    ) -> impl Future<Output = Result<Function, OpError>> + Send;

    /// Lists a page of functions, by name.
    fn list_functions(
        &self,
        cx: &Call,
        req: ListFunctionsRequest,
    ) -> impl Future<Output = Result<FunctionPage, OpError>> + Send;

    /// Starts a run of a function, queued and due at once.
    fn start_run(
        &self,
        cx: &Call,
        req: StartRunRequest,
    ) -> impl Future<Output = Result<StartRunResponse, OpError>> + Send;

    /// Creates a run carrying its source's recorded steps before `from_step`.
    fn fork_run(
        &self,
        cx: &Call,
        req: ForkRunRequest,
    ) -> impl Future<Output = Result<ForkRunResponse, OpError>> + Send;

    /// Reads one run by ID.
    fn get_run(
        &self,
        cx: &Call,
        req: GetRunRequest,
    ) -> impl Future<Output = Result<Run, OpError>> + Send;

    /// Lists a page of runs, newest first, without inputs or outputs.
    fn list_runs(
        &self,
        cx: &Call,
        req: ListRunsRequest,
    ) -> impl Future<Output = Result<RunPage, OpError>> + Send;

    /// Reads a page of a run's journal, or of one step's entries, oldest first.
    fn get_run_journal(
        &self,
        cx: &Call,
        req: GetRunJournalRequest,
    ) -> impl Future<Output = Result<RunJournal, OpError>> + Send;

    /// Says why a run is where it is, and what would move it.
    fn explain_run(
        &self,
        cx: &Call,
        req: ExplainRunRequest,
    ) -> impl Future<Output = Result<Explanation, OpError>> + Send;

    /// Moves a run that has not ended to another code label.
    fn relabel_run(
        &self,
        cx: &Call,
        req: RelabelRunRequest,
    ) -> impl Future<Output = Result<RelabelRunResponse, OpError>> + Send;

    /// Claims one due run of the functions named, under a lease; `None` when none is due.
    fn claim_run(
        &self,
        cx: &Call,
        req: ClaimRunRequest,
    ) -> impl Future<Output = Result<Option<Claim>, OpError>> + Send;

    /// Asks the engine about a step of a claimed run.
    fn begin_step(
        &self,
        cx: &Call,
        req: BeginStepRequest,
    ) -> impl Future<Output = Result<BeginStepResponse, OpError>> + Send;

    /// Reports a step's output.
    fn complete_step(
        &self,
        cx: &Call,
        req: CompleteStepRequest,
    ) -> impl Future<Output = Result<CompleteStepResponse, OpError>> + Send;

    /// Reports a step's failure.
    fn fail_step(
        &self,
        cx: &Call,
        req: FailStepRequest,
    ) -> impl Future<Output = Result<FailStepResponse, OpError>> + Send;

    /// Completes a claimed run with its output.
    fn complete_run(
        &self,
        cx: &Call,
        req: CompleteRunRequest,
    ) -> impl Future<Output = Result<RunEnd, OpError>> + Send;

    /// Reports a run's failure or names a step's recorded failure.
    fn fail_run(
        &self,
        cx: &Call,
        req: FailRunRequest,
    ) -> impl Future<Output = Result<FailRunResponse, OpError>> + Send;

    /// Renews the leases named; the answer holds one result per lease, in input order.
    fn heartbeat(
        &self,
        cx: &Call,
        req: HeartbeatRequest,
    ) -> impl Future<Output = Result<HeartbeatResponse, OpError>> + Send;

    /// Gives a claimed run back, due now: the time it is due.
    fn release_run(
        &self,
        cx: &Call,
        req: ReleaseRunRequest,
    ) -> impl Future<Output = Result<Timestamp, OpError>> + Send;
}

/// Calls a macro with the operation table, grouped by wire service in [`Operation::ALL`] order.
///
/// Each row has a Rust method name, an [`Operation`] variant, a domain request type and its
/// wire request name, a domain answer type and its wire answer name, a scope and an effect.
/// Write the wire request as `wire::RequestName` and the wire answer as a bare identifier.
/// Both names come from `ironflowx_proto::wire`. Scopes are [`Scope`] variant names or
/// `none` for any valid key. Effects are `changes` and `reads`.
/// The RPC name is `ironflowx.v1.<Service>/<Variant>`.
///
/// The callback receives the domain types as written. Bring the types it uses into scope from
/// `ironflowx_proto` and import [`ironflowx_core::Timestamp`] for the `release_run` answer.
/// Adding a row is additive. Changing the row format is a breaking change.
///
/// ```
/// use ironflowx_proto::for_each_operation;
///
/// macro_rules! collect_methods {
///     ($($service:ident {
///         $($method:ident $variant:ident: $request:ty | wire::$wire_request:ident
///             => $answer:ty | $wire_answer:ident,
///             scope $scope:ident, $effect:ident;)*
///     })*) => {
///         [$($(stringify!($method),)*)*]
///     };
/// }
///
/// let methods = for_each_operation!(collect_methods);
/// assert_eq!(methods[0], "emit");
/// ```
#[macro_export]
macro_rules! for_each_operation {
    ($($callback:tt)+) => {
        $($callback)+! {
            EventService {
                emit Emit: EmitRequest | wire::EmitRequest
                    => EmitResponse | EmitResponse, scope Write, changes;
                emit_batch EmitBatch: EmitBatchRequest | wire::EmitBatchRequest
                    => EmitBatchResponse | EmitBatchResponse, scope Write, changes;
                get_event GetEvent: GetEventRequest | wire::GetEventRequest
                    => Event | Event, scope Read, reads;
                list_events ListEvents: ListEventsRequest | wire::ListEventsRequest
                    => EventPage | ListEventsResponse, scope Read, reads;
            }
            IdentityService {
                whoami Whoami: WhoamiRequest | wire::WhoamiRequest
                    => Whoami | WhoamiResponse, scope none, reads;
            }
            EnvironmentService {
                list_environments ListEnvironments: ListEnvironmentsRequest
                    | wire::ListEnvironmentsRequest
                    => Vec<Environment> | ListEnvironmentsResponse, scope Read, reads;
            }
            KeyService {
                create_key CreateKey: CreateKeyRequest | wire::CreateKeyRequest
                    => CreatedKey | CreateKeyResponse, scope Admin, changes;
                list_keys ListKeys: ListKeysRequest | wire::ListKeysRequest
                    => KeyPage | ListKeysResponse, scope Admin, reads;
                revoke_key RevokeKey: RevokeKeyRequest | wire::RevokeKeyRequest
                    => () | RevokeKeyResponse, scope Admin, changes;
            }
            FunctionService {
                put_function PutFunction: PutFunctionRequest | wire::PutFunctionRequest
                    => PutFunctionResponse | PutFunctionResponse, scope Write, changes;
                get_function GetFunction: GetFunctionRequest | wire::GetFunctionRequest
                    => Function | Function, scope Read, reads;
                list_functions ListFunctions: ListFunctionsRequest | wire::ListFunctionsRequest
                    => FunctionPage | ListFunctionsResponse, scope Read, reads;
            }
            RunService {
                fork_run ForkRun: ForkRunRequest | wire::ForkRunRequest
                    => ForkRunResponse | ForkRunResponse, scope Write, changes;
                start_run StartRun: StartRunRequest | wire::StartRunRequest
                    => StartRunResponse | StartRunResponse, scope Write, changes;
                get_run GetRun: GetRunRequest | wire::GetRunRequest
                    => Run | Run, scope Read, reads;
                list_runs ListRuns: ListRunsRequest | wire::ListRunsRequest
                    => RunPage | ListRunsResponse, scope Read, reads;
                get_run_journal GetRunJournal: GetRunJournalRequest
                    | wire::GetRunJournalRequest
                    => RunJournal | GetRunJournalResponse, scope Read, reads;
                explain_run ExplainRun: ExplainRunRequest | wire::ExplainRunRequest
                    => Explanation | Explanation, scope Read, reads;
                relabel_run RelabelRun: RelabelRunRequest | wire::RelabelRunRequest
                    => RelabelRunResponse | RelabelRunResponse, scope Write, changes;
            }
            ExecutionService {
                claim_run ClaimRun: ClaimRunRequest | wire::ClaimRunRequest
                    => Option<Claim> | ClaimRunResponse, scope Execute, changes;
                begin_step BeginStep: BeginStepRequest | wire::BeginStepRequest
                    => BeginStepResponse | BeginStepResponse, scope Execute, changes;
                complete_step CompleteStep: CompleteStepRequest | wire::CompleteStepRequest
                    => CompleteStepResponse | CompleteStepResponse, scope Execute, changes;
                fail_step FailStep: FailStepRequest | wire::FailStepRequest
                    => FailStepResponse | FailStepResponse, scope Execute, changes;
                complete_run CompleteRun: CompleteRunRequest | wire::CompleteRunRequest
                    => RunEnd | CompleteRunResponse, scope Execute, changes;
                fail_run FailRun: FailRunRequest | wire::FailRunRequest
                    => FailRunResponse | FailRunResponse, scope Execute, changes;
                heartbeat Heartbeat: HeartbeatRequest | wire::HeartbeatRequest
                    => HeartbeatResponse | HeartbeatResponse, scope Execute, changes;
                release_run ReleaseRun: ReleaseRunRequest | wire::ReleaseRunRequest
                    => Timestamp | ReleaseRunResponse, scope Execute, changes;
            }
        }
    };
}

macro_rules! define_operations {
    (@scope none) => { None };
    (@scope $scope:ident) => { Some(Scope::$scope) };
    (@effect changes) => { true };
    (@effect reads) => { false };
    ($(
        $service:ident {
            $($method:ident $variant:ident: $request:ty | wire::$wire_request:ident
                => $answer:ty | $wire_answer:ident,
                scope $scope:ident, $effect:ident;)*
        }
    )*) => {
        /// Every operation, one per method of [`Operations`].
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Operation {
            $($($variant,)*)*
        }

        impl Operation {
            /// Every operation, in the order of the trait's methods.
            pub const ALL: &'static [Self] = &[$($(Self::$variant,)*)*];

            /// The RPC that carries it on the wire, `<package>.<Service>/<Method>`.
            pub const fn rpc(self) -> &'static str {
                match self {
                    $($(
                        Self::$variant => concat!(
                            "ironflowx.v1.", stringify!($service), "/", stringify!($variant)
                        ),
                    )*)*
                }
            }

            /// True when the operation may append to the ledger or change keys.
            /// Any call may still record its own key's expiry as it is refused (D42).
            pub const fn changes_state(self) -> bool {
                match self {
                    $($(Self::$variant => define_operations!(@effect $effect),)*)*
                }
            }
        }

        /// The scope each operation requires. `None` means any valid key.
        /// Each row declares its scope (D37).
        pub const fn required_scope(op: Operation) -> Option<Scope> {
            match op {
                $($(Operation::$variant => define_operations!(@scope $scope),)*)*
            }
        }
    };
}

for_each_operation!(define_operations);

/// Who is calling: the key as presented, a grant in its place, or neither (D2, D45, D121). Not
/// `Clone`, since the key is a [`Secret`]:
///
/// ```compile_fail,E0599
/// # use ironflowx_proto::Call;
/// fn copy(c: Call) -> (Call, Call) { (c.clone(), c) }
/// ```
pub struct Call {
    key: Option<Secret>,
    /// Unwind-safe as a key is, so `Call` keeps the auto traits it had before it held one.
    grant: Option<Box<dyn Any + Send + Sync + UnwindSafe + RefUnwindSafe>>,
}

/// Prints no field, so the key cannot reach a log through `{:?}`.
impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call").finish_non_exhaustive()
    }
}

impl Call {
    /// A call that carries no credential.
    pub const fn anonymous() -> Self {
        Self {
            key: None,
            grant: None,
        }
    }

    /// A call that presents `key`, the whole key text.
    pub const fn with_key(key: Secret) -> Self {
        Self {
            key: Some(key),
            grant: None,
        }
    }

    /// A call that carries `grant` in place of a key: a value of a type only its maker can name,
    /// as the engine's `embedder_call` makes, so only that maker reads it. No wire message has a
    /// field for it, so no door makes one (D121).
    pub fn with_grant(grant: impl Any + Send + Sync + UnwindSafe + RefUnwindSafe) -> Self {
        Self {
            key: None,
            grant: Some(Box::new(grant)),
        }
    }

    /// The key as presented, if any.
    pub const fn key(&self) -> Option<&Secret> {
        self.key.as_ref()
    }

    /// The grant it carries, if any.
    pub fn grant(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.grant.as_deref().map(|g| g as &(dyn Any + Send + Sync))
    }
}

/// A failed call: `kind.retryable()` says whether any call that failed so may be sent again
/// unchanged, the message explains, and the hint, when there is one, says what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    pub kind: ErrorKind,
    pub message: String,
    pub hint: Option<String>,
    /// An optional stable code for a specific refusal. Handle absent or unfamiliar
    /// codes using the kind.
    pub reason: Option<String>,
}

impl OpError {
    /// The reason of an `Unavailable` that says the engine is stopping: a drain's refusal of a
    /// claim, and a door's refusal of any call once it has stopped serving (D192). A client claims
    /// no more; an engine before it says so only in text.
    pub const ENGINE_STOPPING: &'static str = "engine_stopping";
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for OpError {}

/// One event to emit. Absent fields are `None`, never an empty value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmitRequest {
    pub name: String,
    /// The bytes of one JSON value; `None` stores `null` (D22). Under a content type, that type's
    /// bytes; `None` stores none.
    pub data: Option<Vec<u8>>,
    /// `None`: the data is JSON (D138).
    pub content_type: Option<ContentType>,
    /// The bytes of one JSON object.
    pub metadata: Option<Vec<u8>>,
    /// `None` stores 1.
    pub version: Option<i64>,
    /// `None`: no key.
    pub idempotency_key: Option<String>,
}

/// The answer to an emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmitResponse {
    pub event_id: EventId,
    /// True when the idempotency key matched an earlier event, whose ID this is.
    pub duplicate: bool,
}

/// Events to emit together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmitBatchRequest {
    pub items: Vec<EmitRequest>,
}

/// The answer to a batch emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmitBatchResponse {
    /// One per input item, in input order.
    pub items: Vec<Result<EmitResponse, OpError>>,
}

/// Which event to read. The default is an empty event ID, answered `NotFound`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GetEventRequest {
    /// The ID as text; one that does not parse is answered `NotFound`.
    EventId(String),
    /// The exact idempotency key in the calling key's environment.
    IdempotencyKey(String),
}

impl Default for GetEventRequest {
    fn default() -> Self {
        Self::EventId(String::new())
    }
}

/// A stored event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub event_id: EventId,
    pub name: String,
    /// The bytes as sent; the JSON `null` when none were, or none under a content type.
    pub data: Vec<u8>,
    /// `None`: the data is JSON (D138).
    pub content_type: Option<ContentType>,
    pub metadata: Option<Vec<u8>>,
    pub version: i64,
    pub idempotency_key: Option<String>,
    pub time: Timestamp,
    /// Who emitted it; every event of a batch carries the batch's one emitter.
    pub emitted_by: Emitter,
}

/// Which page of events to list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListEventsRequest {
    /// `None` takes event rules' default; zero cannot be expressed.
    pub limit: Option<NonZeroU32>,
    /// The `next` of the previous page; `None` starts at the newest matching event.
    pub cursor: Option<String>,
    /// Match this name exactly, including case. Repeat it when continuing a filtered list.
    pub name: Option<String>,
}

/// A page of events. It can hold fewer than the limit and not be the last: it stops before its
/// data and metadata pass 3 MiB, though a page holds at least one event if any is left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventPage {
    /// Newest first.
    pub events: Vec<Event>,
    /// The cursor for the next page; `None` on the last page.
    pub next: Option<String>,
}

/// Asks which key is calling. Takes nothing: a call reaches only its key's environment (LED-7).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhoamiRequest {}

/// The calling key, as it sees itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Whoami {
    /// `None` for an embedder's call, which holds no key and which no door carries (D121).
    pub key_id: Option<KeyId>,
    pub scopes: BTreeSet<Scope>,
    pub environment: Address,
    /// `None`: the key never expires.
    pub expires_at: Option<Timestamp>,
}

/// Asks which environments the calling key reaches: only its own (LED-7).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListEnvironmentsRequest {}

/// An environment a key reaches. It carries its `EnvRef`, never a bare ID (LED-9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub env: EnvRef,
    pub name: String,
    pub address: Address,
    pub project_id: ProjectId,
    pub created_at: Timestamp,
}

/// A key to create. No field names an environment: the calling key's is used (LED-7).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateKeyRequest {
    /// Empty: `{read}` (D27).
    pub scopes: BTreeSet<Scope>,
    /// `None`: no expiry, allowed only when the creator has none.
    pub expires_at: Option<Timestamp>,
    /// 0 to [`limits::MAX_KEY_LABEL_BYTES`] bytes of UTF-8, no control character.
    pub label: Option<String>,
    /// Require a label and refuse with `Conflict` if a key with that exact label is unrevoked
    /// and has no recorded expiry in this environment (D135).
    pub if_label_absent: bool,
}

/// A created key: its secret, returned only here, and what is listed about it. Neither `Clone`
/// nor `PartialEq`, so the secret is not copied or compared:
///
/// ```compile_fail,E0599
/// # use ironflowx_proto::CreatedKey;
/// fn copy(k: CreatedKey) -> (CreatedKey, CreatedKey) { (k.clone(), k) }
/// ```
///
/// ```compile_fail,E0369
/// # fn same(a: &ironflowx_proto::CreatedKey, b: &ironflowx_proto::CreatedKey) -> bool { a == b }
/// ```
pub struct CreatedKey {
    pub key: Secret,
    pub info: KeyInfo,
}

/// Prints the key's information, never the key.
impl fmt::Debug for CreatedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedKey")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// What is known about a key, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    pub key_id: KeyId,
    pub label: Option<String>,
    pub scopes: BTreeSet<Scope>,
    pub origin: KeyOrigin,
    /// The key, or the embedder (D121), that created it; `None` for a key neither created.
    pub created_by: Option<Emitter>,
    pub created_at: Timestamp,
    /// `None`: it never expires.
    pub expires_at: Option<Timestamp>,
    pub status: KeyStatus,
}

/// Whether a key works: `Revoked` once revoked, whatever its expiry; otherwise `Expired` from
/// its expiry, or once refused as expired; otherwise `Active`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyStatus {
    Active,
    Expired,
    Revoked,
}

/// Which page of keys to list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListKeysRequest {
    /// `None` takes the engine's default, 100; above 1,000 clamps to 1,000.
    pub limit: Option<NonZeroU32>,
    /// The `next` of the previous page; `None` starts at the newest key.
    pub cursor: Option<String>,
    /// An exact, case-sensitive label filter across all statuses. Keep it across pages.
    pub label: Option<String>,
}

/// A page of keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPage {
    /// Newest first.
    pub keys: Vec<KeyInfo>,
    /// The cursor for the next page; `None` on the last page.
    pub next: Option<String>,
}

/// Which key to revoke.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevokeKeyRequest {
    /// The key ID as text; one that does not parse is answered `NotFound`.
    pub key_id: String,
}

/// A function's definition to put. It replaces the whole definition of its name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PutFunctionRequest {
    /// 1 to [`limits::MAX_FUNCTION_NAME_BYTES`] bytes of `[A-Za-z0-9._-]`.
    pub name: String,
    /// The code label, likewise.
    pub code: String,
    /// At most 10 exact event names the engine does not own, none repeated.
    pub triggers: Vec<String>,
    /// The retry policy: a failure that is not final, and not of a once step, is retried while
    /// attempts are left, after a delay that doubles from the first to the longest, give or take
    /// a tenth. A field that is `None` takes its default when the policy is used. 1 to 100
    /// attempts; `None`: 10.
    pub max_attempts: Option<u32>,
    /// 1 to 3,600; `None`: 1.
    pub first_delay_seconds: Option<u32>,
    /// 1 to 86,400, and not below `first_delay_seconds` when both are put; `None`: 300, or
    /// `first_delay_seconds` if longer.
    pub max_delay_seconds: Option<u32>,
    /// Seconds from a run's creation to its deadline, 1 to 31,622,400 (366 days); `Some(0)` or
    /// `None`: none.
    pub run_timeout_seconds: Option<u32>,
    /// Seconds one begin of a step may take, 1 to 86,400, unless the begin asks for less;
    /// `Some(0)` or `None`: none.
    pub step_timeout_seconds: Option<u32>,
}

/// The answer to a put.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutFunctionResponse {
    pub function: Function,
    /// False when the definition was already the one put: nothing was appended.
    pub changed: bool,
}

/// Which function to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GetFunctionRequest {
    pub name: String,
}

/// Which page of functions to list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFunctionsRequest {
    /// `None` takes execution rules' default; zero cannot be expressed.
    pub limit: Option<NonZeroU32>,
    /// The `next` of the previous page; `None` starts at the first name.
    pub cursor: Option<String>,
}

/// A page of functions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionPage {
    /// In name order.
    pub functions: Vec<Function>,
    /// The cursor for the next page; `None` on the last page.
    pub next: Option<String>,
}

/// A function as put. A policy field is `None` when it was not put.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    pub name: String,
    pub code: String,
    /// In name order.
    pub triggers: Vec<String>,
    pub max_attempts: Option<u32>,
    pub first_delay_seconds: Option<u32>,
    pub max_delay_seconds: Option<u32>,
    pub put_at: Timestamp,
    pub put_by: Emitter,
    /// `None`: no run timeout.
    pub run_timeout_seconds: Option<u32>,
    /// `None`: no step timeout of its own.
    pub step_timeout_seconds: Option<u32>,
}

/// A run to start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartRunRequest {
    /// The function's name; one that does not exist is answered `NotFound`.
    pub function: String,
    /// The run's input, JSON text under event data's rules, at most [`limits::MAX_DATA_BYTES`]
    /// bytes; `None`: `null`.
    pub input: Option<Vec<u8>>,
    /// 1 to 256 bytes, no NUL. A start again with it answers the run it started or a fork made,
    /// of the same function; of another function it is `Conflict`. Start keys do not meet
    /// events' keys.
    pub idempotency_key: Option<String>,
}

/// A fork uses the source run's input and the outcomes before `from_step`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForkRunRequest {
    pub run_id: String,
    pub from_step: u32,
    pub code: Option<String>,
    /// 1 to 256 bytes, no NUL, in start keys' space (D102): a fork again with it that passes the
    /// request's rules and the source's recorded steps answers the run it made, whatever
    /// `from_step` and `code`, as does a start of the same function; a key that started or
    /// forked a run of another function is `Conflict`.
    pub idempotency_key: Option<String>,
}

/// The fork's run, or the run its key already made: a start's answer.
pub type ForkRunResponse = StartRunResponse;

/// The immediate source of a fork and the first step it may perform again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForkSource {
    pub run_id: RunId,
    pub step: u32,
}

/// The answer to a start or a fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRunResponse {
    pub run_id: RunId,
    /// True when the idempotency key had started or forked this run already: nothing was
    /// appended.
    pub duplicate: bool,
}

/// Which run to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GetRunRequest {
    /// The ID as text; one that does not parse is answered `NotFound`.
    pub run_id: String,
    /// The run's [`Run::journal_length`] as the caller last read it. A wait needs it.
    pub seen_journal_length: Option<u32>,
    /// In a claim's range of seconds ([`ClaimRunRequest::wait_seconds`]). `None` or 0: answer at
    /// once. How long to wait, appending nothing, for the run's journal length to differ from
    /// `seen_journal_length`; the run is answered as it is either way.
    pub wait_seconds: Option<u32>,
}

/// Which run's journal to read, and which page of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GetRunJournalRequest {
    /// The ID as text; one that does not parse is answered `NotFound`.
    pub run_id: String,
    /// Only the entries of the step at this position: its begins, failures and completion, or in
    /// a fork its carried entry. A position the run never reached is an empty page; 0 is
    /// `Invalid`, with reason
    /// `position_out_of_range`.
    pub position: Option<u32>,
    /// `None` takes the journal's default of 20; zero cannot be expressed. A page also stops
    /// before its inputs, outputs and errors pass 3 MiB, with at least one entry.
    pub limit: Option<NonZeroU32>,
    /// The `next` of the previous page of this run's journal; `None` starts at its first entry.
    pub cursor: Option<String>,
}

/// Which run to explain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExplainRunRequest {
    /// The ID as text; one that does not parse is answered `NotFound`.
    pub run_id: String,
}

/// Why a run is where it is, and what would move it, from committed state, the event clock and
/// the time the engine opened, which a claim reads too: asked twice with nothing committed
/// between, at one time, it answers the same, until the engine reopens.
/// `reason` is one of an open set, and each fact is set for the reasons its comment names: a
/// client that meets a reason it does not know reads the facts that are set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explanation {
    pub run_id: RunId,
    pub status: RunStatus,
    /// `waiting_for_claim`, `retry_delay`, `sleeping`, `leased`, `lease_lapsed`, `completed` or
    /// `failed` in this release.
    pub reason: String,
    /// The run's code label.
    pub code: String,
    /// `waiting_for_claim`: its due time.
    pub since: Option<Timestamp>,
    /// `waiting_for_claim`: `created`, `forked`, `released`, `retried`, `relabelled` or `slept`,
    /// the last thing that left the run queued.
    pub queued_because: Option<String>,
    /// `waiting_for_claim`, `lease_lapsed`: the function's code label, when it differs.
    pub function_code: Option<String>,
    /// `waiting_for_claim`, `lease_lapsed`: how many runs of the function on the run's label an
    /// execution holds.
    pub leased_on_label: Option<u64>,
    /// `retry_delay`: when the run is due again; `sleeping`: when the sleep is due.
    pub due_at: Option<Timestamp>,
    /// `retry_delay`: the step retried, `None` for the body; `sleeping`: the sleep; `leased`,
    /// `lease_lapsed`: the open step.
    pub step: Option<StepRef>,
    /// `retry_delay`: the failures so far, and the most allowed.
    pub attempt: Option<u32>,
    pub max_attempts: Option<u32>,
    /// `retry_delay`: the failure retried; `failed`: the run's error.
    pub error: Option<RunError>,
    /// `leased`, `completed`, `failed`: the execution that holds the run, or ended it.
    pub execution: Option<u32>,
    /// `leased`: who holds it.
    pub held_by: Option<Emitter>,
    /// `leased`, `lease_lapsed`: the lease's deadline.
    pub lease_until: Option<Timestamp>,
    /// `leased`: the open step's deadline, when the begin of the execution that holds the run set
    /// one.
    pub step_deadline: Option<Timestamp>,
    /// `lease_lapsed`: when the lease lapsed, so the run was due.
    pub claimable_at: Option<Timestamp>,
    /// `lease_lapsed`: leases lost in a row, and how many fail the run.
    pub lost_leases: Option<u32>,
    pub max_lost_leases: Option<u32>,
    /// `completed`, `failed`: when it ended.
    pub ended_at: Option<Timestamp>,
    /// Every reason: the run a fork was made from and the first step it may perform again;
    /// `None` for a run that is not a fork.
    pub forked_from: Option<ForkSource>,
    /// Every reason: the run's deadline; `None` for a run with none. One that has passed and not
    /// fired is a fact, not a reason.
    pub deadline: Option<Timestamp>,
    /// What would move the run.
    pub next: Vec<Next>,
}

/// An operation that would move a run: sent as it stands while the run is as explained, it is
/// not refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Next {
    /// The operation's name, as the operation table gives it: the last part of
    /// [`Operation::rpc`].
    pub operation: String,
    /// The operation's whole request, JSON text.
    pub request: String,
    pub scope: Scope,
    /// What sending it does, in one sentence.
    pub effect: String,
}

/// Which run to relabel, and to which code label.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelabelRunRequest {
    /// The ID as text; one that does not parse is answered `NotFound`.
    pub run_id: String,
    /// The new code label, under a put's rules for one, else `Invalid`.
    pub code: String,
    /// Refuse a change of label while an execution holds the run, `Conflict` with the reason
    /// `run_held`. A run that has not ended and is already on `code` answers `changed: false`
    /// either way; an ended run is `Conflict`, `run_ended`.
    pub if_unheld: bool,
}

/// The answer to a relabel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelabelRunResponse {
    /// The run as it is after.
    pub run: Run,
    /// False when the run was on that label already: nothing was appended.
    pub changed: bool,
}

/// A page of a run's journal, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunJournal {
    pub entries: Vec<JournalEntry>,
    /// The cursor for the next page; `None` on the last page.
    pub next: Option<String>,
}

/// One entry of a run's journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// From 1 in its run, with no gap.
    pub number: u32,
    /// The event-clock time of the record that made it.
    pub at: Timestamp,
    /// Who made it.
    pub by: Emitter,
    pub kind: JournalKind,
}

/// What a journal entry says happened, with that kind's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalKind {
    ForkTo {
        run: RunId,
        step: u32,
    },
    ForkFrom {
        function: String,
        code: String,
        input: Option<Vec<u8>>,
        event_id: Option<EventId>,
        source: ForkSource,
        /// The fork's deadline, as the fork set it.
        deadline: Option<Timestamp>,
    },
    Carried {
        position: u32,
        name: String,
        once: bool,
        input: Option<Vec<u8>>,
        output: Option<Vec<u8>>,
        error: Option<RunError>,
        origin: RunId,
    },
    /// An event or a direct start created the run: it names its event or carries its input.
    Created {
        function: String,
        code: String,
        input: Option<Vec<u8>>,
        event_id: Option<EventId>,
        /// The run's deadline, as its creation set it.
        deadline: Option<Timestamp>,
    },
    /// A claim took the run, until `lease_until` as the claim set it; `lost_leases`, counting
    /// this one, when it took a running run.
    Claimed {
        execution: u32,
        lease_until: Timestamp,
        lost_leases: Option<u32>,
    },
    /// The executor gave the run back, or a sleep queued it until `due_at`.
    Released {
        execution: u32,
        due_at: Timestamp,
    },
    /// The run's code label changed; `execution`, the one the relabel ended, when the run was
    /// running.
    Relabelled {
        from: String,
        to: String,
        execution: Option<u32>,
    },
    /// A step was begun, for the first time or again by a later execution.
    StepBegan {
        execution: u32,
        position: u32,
        name: String,
        once: bool,
        /// JSON text, if one was sent.
        input: Option<Vec<u8>>,
        /// A sleep: when it is due.
        sleep_until: Option<Timestamp>,
        /// The deadline this begin set, if any.
        deadline: Option<Timestamp>,
    },
    /// A step's output was recorded, JSON text.
    StepCompleted {
        execution: u32,
        position: u32,
        output: Vec<u8>,
    },
    /// A step's failure: retried at `due_at`, or final without one.
    StepFailed {
        execution: u32,
        position: u32,
        error: RunError,
        attempt: u32,
        due_at: Option<Timestamp>,
    },
    /// A failure outside any step; the run is retried at `due_at`.
    BodyFailed {
        execution: u32,
        error: RunError,
        attempt: u32,
        due_at: Timestamp,
    },
    /// The run ended with its output, JSON text.
    Completed {
        execution: u32,
        output: Vec<u8>,
    },
    /// The run ended with an error; `lost_leases` when the tenth lost lease ended it.
    /// `body_failures`: the run's failures outside any step, as it ended.
    Failed {
        execution: u32,
        error: RunError,
        lost_leases: Option<u32>,
        body_failures: u32,
    },
}

/// Which page of runs to list, and which runs: those that match each filter that is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListRunsRequest {
    /// Only runs of this function.
    pub function: Option<String>,
    /// Only runs on this code label now; one outside a label's rules is `Invalid`.
    pub code: Option<String>,
    pub status: Option<RunStatus>,
    /// Only runs this event created, as text; one that does not exist or does not parse lists
    /// none.
    pub event_id: Option<String>,
    /// `None` takes execution rules' default; zero cannot be expressed.
    pub limit: Option<NonZeroU32>,
    /// The `next` of the previous page; `None` starts at the newest run.
    pub cursor: Option<String>,
}

/// A page of runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPage {
    /// Newest first.
    pub runs: Vec<RunSummary>,
    /// The cursor for the next page; `None` on the last page.
    pub next: Option<String>,
}

/// A run as a list shows it: without its input or output, and its error without its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    pub run_id: RunId,
    pub function: String,
    /// The run's code label: the function's, or one a fork selected, when the run was created;
    /// changed only by a relabel.
    pub code: String,
    pub status: RunStatus,
    /// The event that created the run; `None` for a started run.
    pub event_id: Option<EventId>,
    pub created_at: Timestamp,
    pub created_by: Emitter,
    /// While queued.
    pub due_at: Option<Timestamp>,
    /// The current execution's number; 0 before the first claim.
    pub execution: u32,
    /// While running.
    pub lease_until: Option<Timestamp>,
    /// How many steps have been begun.
    pub steps: u32,
    /// The open step's name, if one is open.
    pub step: Option<String>,
    /// Leases lost in a row without progress; the tenth fails the run.
    pub lost_leases: u32,
    /// The last error, once one is recorded: its code, if it has one, and the step it names.
    pub error: Option<ListedError>,
    pub ended_at: Option<Timestamp>,
    /// Failures reported outside steps.
    pub body_failures: u32,
}

/// A run's status. It changes only when a record commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunStatus {
    Queued,
    Running,
    Completed,
    Failed,
}

/// A run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub forked_from: Option<ForkSource>,
    pub run_id: RunId,
    pub function: String,
    /// The run's code label: the function's, or one a fork selected, when the run was created;
    /// changed only by a relabel.
    pub code: String,
    pub status: RunStatus,
    /// A started run's input, JSON text; `None` for a run an event created.
    pub input: Option<Vec<u8>>,
    pub created_at: Timestamp,
    pub created_by: Emitter,
    /// While queued.
    pub due_at: Option<Timestamp>,
    /// The current execution's number; 0 before the first claim.
    pub execution: u32,
    /// While running.
    pub lease_until: Option<Timestamp>,
    /// How many steps have been begun.
    pub steps: u32,
    /// The open step's name, if one is open.
    pub step: Option<String>,
    /// Leases lost in a row without progress; the tenth fails the run.
    pub lost_leases: u32,
    /// Failures reported outside steps.
    pub body_failures: u32,
    /// JSON text, once completed.
    pub output: Option<Vec<u8>>,
    /// The last error, once one is recorded.
    pub error: Option<RunError>,
    pub ended_at: Option<Timestamp>,
    /// The event that created the run; `None` for a started run, which has its input.
    pub event_id: Option<EventId>,
    /// When the engine fails the run with `ironflowx.run_timed_out` if it has not ended: its
    /// creation's time plus its function's run timeout. `None`: none.
    pub deadline: Option<Timestamp>,
    /// While running, the deadline the begin of the execution that holds the run set for the
    /// open step, if it set one: that begin's time plus the lower of its function's step timeout
    /// and its own. A fire fails the attempt with `ironflowx.step_timed_out` once it, and the
    /// engine's open plus the lease's length too, have passed.
    pub step_deadline: Option<Timestamp>,
    /// The number of the run's last journal entry: every entry raises it, and nothing else does.
    pub journal_length: u32,
}

/// A run's error. A code that begins with `ironflowx.` is the engine's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunError {
    pub code: Option<String>,
    pub message: String,
    /// The step it is about: of a step's failure, or of a step-order mismatch.
    pub step: Option<StepRef>,
}

/// A run's error as a list shows it: its code and the step it names, without its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedError {
    /// Absent when the failure was reported without one.
    pub code: Option<String>,
    pub step: Option<StepRef>,
}

/// A step, as an error names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRef {
    pub position: u32,
    pub name: String,
}

/// A claim: the functions it takes a run of, as `name@code`, and the lease it asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimRunRequest {
    /// 1 to 100 different `name@code` pairs.
    pub functions: Vec<String>,
    /// 10 to 900; `None`: 60.
    pub lease_seconds: Option<u32>,
    /// 0 to 20; `None`: 20. How long the claim waits for a run to be due, appending nothing.
    pub wait_seconds: Option<u32>,
}

/// A run a claim took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    /// The run, and this execution's number.
    pub lease: Lease,
    pub function: String,
    pub code: String,
    /// A started run's input, JSON text; `None` for a run an event created.
    pub input: Option<Vec<u8>>,
    pub lease_until: Timestamp,
    /// A third of the lease's length.
    pub renew_after_seconds: u32,
    /// The event that created the run, whole; `None` for a started run.
    pub event: Option<Event>,
}

/// A question about a step of a claimed run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BeginStepRequest {
    /// `<run-id>.<execution>`, as a claim answered it.
    pub lease: String,
    /// From 1: the executor's count of its step calls.
    pub position: u32,
    pub name: String,
    pub once: bool,
    /// JSON text, at most [`limits::MAX_STEP_INPUT_BYTES`] bytes.
    pub input: Option<Vec<u8>>,
    /// A sleep of this many seconds after the begin, 1 to 31,622,400 (366 days): the step's work
    /// is to wait, holding no lease.
    pub sleep_seconds: Option<u32>,
    /// A sleep until then, in place of `sleep_seconds`. A time that has passed completes the step
    /// at once.
    pub sleep_until: Option<Timestamp>,
    /// Seconds this begin may take, 1 to 86,400, with the function's step timeout: the lower one
    /// applies. `Some(0)` or `None`: none of its own. A sleep takes none.
    pub timeout_seconds: Option<u32>,
}

/// What a step call answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginStepResponse {
    /// Do the work; by `timeout_at`, when this begin set a deadline: work not done by then is
    /// stopped, nothing is reported, and the lease is renewed until `Conflict` (D194). Once it
    /// has passed, and the engine's open plus the lease's length too, a fire may fail the
    /// attempt; a report the engine takes before that fire counts, and after it is `Conflict`.
    Run {
        attempt: u32,
        timeout_at: Option<Timestamp>,
    },
    /// The step's recorded output, byte for byte: do not do the work.
    Completed { output: Vec<u8> },
    /// The step's recorded failure: do not do the work; the code sees the error.
    Failed { error: RunError },
    /// The run has ended: stop.
    Ended(RunEnd),
    /// The step is a sleep: the run is queued until `due_at` and this execution is over. Claim
    /// again.
    Sleeping { due_at: Timestamp },
}

/// A run that has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEnd {
    pub run_id: RunId,
    pub status: RunStatus,
    /// The run's last error, as `get_run` reads it.
    pub error: Option<RunError>,
}

/// A step's output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompleteStepRequest {
    pub lease: String,
    pub position: u32,
    /// JSON text; `None` stores `null`.
    pub output: Option<Vec<u8>>,
}

/// What reporting a step's output answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompleteStepResponse {
    /// The step's recorded output: this one, or the first one reported.
    Completed { output: Vec<u8> },
    /// The step's recorded failure, which came first.
    Failed { error: RunError },
}

/// A step's failure. A final report or a report of a `once` step cannot be retried.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailStepRequest {
    pub lease: String,
    pub position: u32,
    pub code: Option<String>,
    pub message: String,
    pub final_failure: bool,
    pub retry_after_seconds: Option<u32>,
}

/// What reporting a step's failure answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailStepResponse {
    Retry { due_at: Timestamp },
    Failed { error: RunError },
    Completed { output: Vec<u8> },
}

/// A run's completion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompleteRunRequest {
    pub lease: String,
    /// How many step positions this execution reached.
    pub steps: u32,
    /// JSON text; `None` stores `null`.
    pub output: Option<Vec<u8>>,
}

/// A run's failure. Either `failed_step` alone, or a message and its optional report fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailRunRequest {
    pub lease: String,
    pub failed_step: Option<u32>,
    pub code: Option<String>,
    pub message: Option<String>,
    /// Presence matters: even `Some(false)` cannot be sent with `failed_step`.
    pub final_failure: Option<bool>,
    pub retry_after_seconds: Option<u32>,
}

/// What reporting a run's failure answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailRunResponse {
    Retry { due_at: Timestamp },
    Ended(RunEnd),
}

/// Leases to renew.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeartbeatRequest {
    /// 1 to 100 different leases, each `<run-id>.<execution>`.
    pub leases: Vec<String>,
}

/// What a heartbeat answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatResponse {
    /// One per lease, in input order: its new deadline, or why it was refused.
    pub results: Vec<Result<Timestamp, OpError>>,
}

/// A claimed run to give back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseRunRequest {
    pub lease: String,
}
