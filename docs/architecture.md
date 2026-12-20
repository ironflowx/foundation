# Architecture

One environment's commit path and the engine in front of it, as foundation crates linked into a host's or an embedder's process, with the HTTP door a host serves the engine through and the proto client that calls it. The first host, the `ironflowx` binary, and its CLI are built in [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow) from these crates, not here (D85).

## C1: Context

![C1 system context](img/c1-context.svg)

The engine is a library: a host opens it on a data directory, and every call to it carries a key, but the embedding process's own call (`Engine::embedder_call`), which carries none and which no door can carry (D121). An embedder that needs no engine opens a ledger in a directory instead.

A host that serves the engine through the HTTP door, as `ironflowx serve` does, is a process. Outside it:

- a client, such as a CLI or an executor, calls the engine over HTTP, by Connect, gRPC or gRPC-Web, with a key, and reaches it no other way;
- an orchestrator watches `/health` and `/ready`, with no key;
- the operator takes the admin key from the host, and reaches the data directory on disk, with no key: from it alone a host recovers an admin key ([Engine open](#engine-open), "Recovery"), and in it, with the process stopped, the segment log's own tool, `segment-log-server repair`, checks a ledger's log and repairs what it can ([When open answers `Corrupt`](#when-open-answers-corrupt)).

On disk, an engine's data directory holds the control plane and the environment's ledger. A ledger's directory holds its commit log, a segment log that the ledger appends to and reads through the library `segment-log-core`, and its read store, which the fold builds from that log ([What is stored](#what-is-stored), [Depends on](#depends-on)). Foundation links that library and nothing else of the segment log: its server, `segment-log-server`, appears only as the operator's repair tool.

## C2: Crates

![C2 crates](img/c2-crates.svg)

Event rules, execution rules, credentials and core are pure. As an engine runs, only the ledger, the control plane, the engine and the host touch disk, the clock and randomness, but for the monotonic clock the HTTP door reads at each call, to time one that ends before the engine takes it, for its log. Outside that, the generator writes its one file at build time, and the proto client, a caller's, reads the system's root certificates when it is made for an `https` URL, which takes `client-tls`, and times each call when given a timeout.

`ironflowx-execution`: execution rules, pure, on `ironflowx-core` and `ironflowx-events`; the ledger and the engine depend on it. Published from 0.4.

Around the engine:

- `ironflowx-proto`, with a wire feature on: the proto, its generated messages and their mapping, and the proto client. It links `connectrpc` and `buffa`, and at build time `connectrpc-build`, `protox` and `buffa-codegen`. With none on, it links only `ironflowx-core`.
- `ironflowx-doors`: the HTTP door, on `ironflowx-proto` and `ironflowx-core`, and no engine crate (SRV-1). Published from 0.4 (D85).
- `ironflowx-host`: readiness, access logs, the engine's timer driver and a bounded HTTP drain, on the door, the engine, `ironflowx-proto` and `ironflowx-core`; opt-in (D133, D179). Published from 0.5 (D164).
- `ironflowx-codegen`: the generator, which a CLI's `build.rs` calls, so it runs at build time and is not in the diagram; on no crate of ours. Published from 0.4 (D85).
- `ironflowx-behaviors` and `ironflowx-crash-test`: the behavior runner and the crash-test harness. They stay in the workspace for verification, are not published, and are not in the diagram ([Host and CLI](#host-and-cli)).

The crash test's hooks are the `__fault-points` feature of `ironflowx-core`, `ironflowx-cell`, `ironflowx-store` and `ironflowx-operations` (D23), and `ci/no-fault-points.sh` fails if a published crate can build with it on by any route but that crate's own `__fault-points`. `ironflowx-execution`'s `__tables-contract` and `ironflowx-authz`'s `__count-ct-eq` are this repository's test hooks too. None of the three features is part of a crate's API.

The `ironflowx` facade lets an embedder opt in to the proto client. The facade's `client` feature enables `ironflowx-proto/client`. Its `client-tls` feature enables `client` and `ironflowx-proto/client-tls`. Both are off by default, so a standalone in-process embedder builds no HTTP stack.

The facade's `proto` module re-exports the original operation types. Rust diagnostics can
refer to them by paths such as `ironflowx::proto::ListEventsRequest`. Each Rust operation request
implements `Default` for construction. Struct update syntax lets the caller set just the fields
it needs. Required fields still need valid values before sending. The default `GetEventRequest`
is an empty event ID, which answers `NotFound` (D132).

## C3: Modules and seams

![C3 modules and seams](img/c3-modules.svg)

Inside the ledger: its interface is the only way in, and everything behind it is implementation. The engine in front of it, with its credentials and control plane, is in [Modules](#modules), a call's way through them in [Keys](#keys) ("Admission").

In front of the engine, in a host, a call goes through:

1. the host, whose accept loop takes the connection and spawns the task that reads the request;
2. the HTTP door, which decodes it and converts it to an `Operations` request, refusing what the wire cannot carry ([Proto](#proto));
3. the slot, which answers `Unavailable` for the engine while it is not open: as it starts, and once it drains;
4. the engine, through `Operations`, with the key the door takes from `Authorization` only then; the answer, or the error, goes back the same way.

`Operations` is a real seam: the engine in process and the proto client over Connect are its two adapters. So is timer driving, drawn above the engine: the driver a host runs calls `fire_due`, which no door serves, or a test or an embedder calls it itself ([Seams](#seams)); `fire_due` submits like any command, as the engine.

## Flows

![Emit, then read your write](img/flow-emit-read.svg)

How a write becomes visible to every reader: [Commit and read](#commit-and-read).

![Open after a crash, and a failed append](img/flow-restart.svg)

The rows behind it: [Open](#open); an engine's are in [Engine open](#engine-open).

![Due times are checked at claim; deadlines are fired](img/flow-timers.svg)

Time moves a run two ways ([Sleep](#sleep), [Run timeouts](#run-timeouts), [Step timeouts](#step-timeouts)): a sleep's or a retry's due time is checked by the next claim, and nothing fires for it; a deadline is committed by the timer driver, which calls `fire_due` once it has passed.

Why a run waits, and moving it: an operator asks for an [explanation](#explain), reads the run's [journal](#the-journal) for its history, and sends the [relabel](#relabel) the explanation offers, which `if_unheld` refuses to change the label while an execution holds the run.

## Modules

![Foundation's layers: the engine admits calls using credentials and the control plane, or the app's own embedder grant. The ledger durably commits events and run state. The engine and ledger use the pure execution rules, which depend on event rules and shared core types. An embedder can also call the ledger directly.](img/layers.svg)

| Module | Does | Interface | Crate |
|---|---|---|---|
| Ledger | Commits a submission of either rule module as one record of ordered entries; answers reads that see every acknowledged commit; mints event and run IDs and stamps event time; signals each commit; tells a waiting claim when a run of its pairs is due, by the event clock; keeps each run's deadline and its open step's, and names the earliest pending; reports whether it has failed, and signals a ledger fault; mints a new environment's ID and incarnation token | `open`, `open_blocking`, `open_existing_blocking`, `submit` (`Submission::{Events, Execution}`), `get_event`, `get_event_by_key`, `list_events`, `get_function`, `list_functions`, `get_run`, `list_runs`, `get_run_journal`, `explain`, `changes`, `claimable`, `next_deadline`, `env`, `state`, `faulted`, `close`, `close_with_state`, `new_env_ref`, `HostClock`, `ManualClock` | `ironflowx-cell` |
| Execution rules | Decides what a function may be, which run a claim takes, who may work on a run (the fence), and what a step call answers; decides a sleep, each deadline, and which timeouts a fire takes and what each writes; makes the engine's events a run's end needs. Pure | `decide`, `trigger`, `fold`, `get_function`, `list_functions`, `get_run`, `run_wait`, `list_runs`, `get_run_journal`, `explain`, `replay`, `claim_pairs`, `lapses_at`, `due`, `next_due`, `step_due_at`, `companions_paired`, `ENGINE_RESERVE`, `encode`, `decode` | `ironflowx-execution` |
| Event rules | Decides what an event is and when an emit is refused; makes and sequences the engine's own events, which it refuses from a client; a refusal may carry a hint. Pure | `decide`, `check_emit`, `check_emit_ref`, `check_name`, `check_value`, `check_key`, `engine_event`, `sequence`, `fold`, queries | `ironflowx-events` |
| `Operations` interface | The operations a client calls, with their request and answer types. Hand-written Rust types, which the wire maps onto (D53) | `Operations` trait and messages | `ironflowx-proto` |
| Proto | Defines an operation once, on the wire (D49) | `proto/ironflowx/v1/*.proto`: services, messages, the method options `cli`, `summary` and `example`, the field option `json_text` | `ironflowx-proto` (the `.proto` files; compiled, `wire::FILE_DESCRIPTOR_SET`) |
| Wire mapping | Converts `Operations` requests and answers to and from wire messages, validating what arrives | `TryFrom` for requests, both ways; `From` for answers sent and `TryFrom` for answers received; `OpError` ↔ `ErrorInfo` ↔ the Connect error | `ironflowx-proto` (`wire`, `server`) |
| Proto client | Calls `Operations` over Connect, sending each `Call`'s key | `Client::new(url)`, `with_timeout`, `Operations` | `ironflowx-proto` (`client`; `client-tls` for `https`) |
| HTTP door | Serves `Operations` over Connect, gRPC and gRPC-Web, with `/health` and `/ready`. Holds no rule | `router(slot)`, `rpc_routes(slot)`, `probe_routes(slot)`, `Slot`, `Readiness` | `ironflowx-doors` (`http`) |
| HTTP host helper | Mounts an open engine with readiness and access logs, runs its timer driver, and closes it after draining HTTP work and ending the driver | `EngineReadiness`, `Logged`, `Mounts`, `serve`, `ServeHandle` | `ironflowx-host` |
| Generator | Derives a CLI's commands from the proto at build time, and refuses a proto that does not say enough | `generate(descriptor_set, out_dir)`, from `build.rs` | `ironflowx-codegen` |
| Engine | Reads whether the bootstrap is marked; opens a data directory, bootstrapping it on first open; admits every call (its key parsed, looked up and verified, and its scope checked, or its grant the engine's own embedder grant) before the handler reaches the ledger or the key records; gives the embedding process its own call; lets a claim wait for a due run, and a read wait for a run to change, without appending, and ends waiting claims and reads when the host drains; reports its health and a ledger fault to the host; checks an emit without a submit; commits the timeouts that are due, and drives that on time; makes a seed for a host to deliver, and reads a key's ID from its text, verifying nothing | `is_bootstrapped`, `Engine::open`, `embedder_call`, `begin_drain`, `health`, `faulted`, `close`, `close_with_state`, `Operations`, `recover_admin_key`, `generate_seed`, `key_id`, `check_emit`, `fire_due`, `drive_timers` | `ironflowx-operations` |
| Credentials | The key format and its digest; whether a presented key is valid for an environment at a time, whether a grant holds a scope, and what a new key may hold, from a key or from the embedding process. Pure | `parse`, `mint`, `verify`, `recheck`, `verify_seed`, `admit`, `may_create`, `may_create_as_embedder` | `ironflowx-authz` |
| Control plane | Remembers which tenants, projects, environments and keys exist, in `control.db` | `ControlPlane::open`, `bootstrap_state`, `ensure_bootstrap`, `undo_bootstrap`, `mark_ledger_created`, `finish_bootstrap`, `check_seed`, `apply_seed`, `lookup_key`, `record_expiry`, `insert_key`, `insert_recovered`, `revoke_key`, `list_keys`, `environment` | `ironflowx-store` |
| Core types | Validated IDs, `EnvRef`, `Lease`, `Emitter`, `SubmitAs`, `Scope`, `KeyOrigin`, `Address`, `Secret`, `ContentType`, `Timestamp`, `SequencedTime`, the `Clock` trait, errors; the size limits of what a caller sends; a page's cursor, `<incarnation token>.<last item>`, which every operation that pages writes and reads | Types, `limits`, `cursor` (`write`, `read`, `read_sequence`) | `ironflowx-core` |
| Facade | Gives embedders one dependency on foundation | Re-exports `core`, `proto`, `cell` and `operations`, not the engine's own `store`, `authz` and `events` (D83). `proto::Client` with `client`, also accepting `https` with `client-tls` | `ironflowx` |

`Engine` is the one in-process `Operations`, so `Operations` always means credentialed (D36). For an event or execution operation it maps the request to a submission or a query and the outcome to an answer, and holds no rule of either module: every check and default is in the rule modules, and the size limits they check are in `ironflowx_core::limits` (D120). `check_emit` runs event rules' checks of one emit without a submit, so an embedder or executor sizes a payload before it sends it instead of learning a limit from a refusal: an emit that admission lets through is refused by event rules, with the same error, exactly when `check_emit` refuses it, unless event sequences are used up. It reads no key, so it cannot say what admission will answer, and checks the request's fields borrowed, through event rules' `check_emit_ref`, so a payload over a limit is refused without a copy (`check_emit_copy.rs`). It submits as its verified grant's `submit_as()`, so an event emitted with a key records `key:<key-id>`; an embedder's call submits as `embedder:<name>`, and a key it creates names it in `created_by` ([Keys](#keys), "The embedder's call"). An embedder that needs no engine calls `Ledger::submit`, `get_event` and `list_events` directly, as `SubmitAs::embedder(name)`; the ledger trusts it.

| Type | Is |
|---|---|
| `Timestamp` | A UTC instant in whole milliseconds since the Unix epoch. Private fields; `from_millis` and `as_millis` (`i64`) are the only conversions (D18) |
| `SequencedTime` | A reading of the event clock. Its one constructor is `#[doc(hidden)]`, and a lint allows it only in `ironflowx-cell` (D17); it compares with itself, never with `Timestamp` or `std::time` |
| `Clock` | A trait in core: `fn now(&self) -> Timestamp`. Core declares it and never calls it. `now` must not panic: it runs on the ledger's writer and under the control plane's lock |
| `EnvRef` | `{ id: EnvironmentId, token: IncarnationToken }`. Text form `<uuid>.<32 hex digits>` via `Display` and `FromStr`, so an embedder can store it. Only the canonical spelling parses: a lowercase, hyphenated UUIDv7 and 32 lowercase hex digits; `EnvironmentId`, `EventId`, `RunId`, `TenantId`, `ProjectId`, `KeyId` and `IncarnationToken` parse the same way |
| `Lease` | An execution's hold on its run: `{ run: RunId, execution: u32 }`, the execution's number counting from 1. Text form `<run-id>.<execution>` via `Display` and `FromStr`, the number in decimal with no sign and no leading zero. A claim answers one, and each call of that execution names it ([the fence](#execution-rules)) |
| `ContentType` | What an event's data is when it is not JSON (D138): `EventStream`, whose MIME text `text/event-stream` is its `as_str`, `Display` and `FromStr` form. An event without one holds JSON |
| `Emitter` | Who emitted an event, as read back: text `key:<key-id>` or `embedder:<name>` via `Display` and `FromStr`. Read-only: nothing converts it into a `SubmitAs` (D36) |
| `SubmitAs` | Who a submission is attributed to, as written: `SubmitAs::embedder(name)`, where the name is 1–128 bytes with no control (Cc), format (Cf) or line or paragraph separator (Zl, Zp) character, so what a reader sees is what was stored, and is not `engine`; `SubmitAs::key(KeyId)`, which a lint confines to the credentials crate (D36); or `SubmitAs::engine()`, the engine's own maker for work no request asks for, written and read back as `embedder:engine`, a form every 0.5 reader parses, which clippy confines to `ironflowx-operations` (D165); `fire_due` submits as it (D171). `Emitter` still parses `embedder:engine`, so a log written by an embedder of that name before 0.6 opens, and reads back as the engine's: a known limit, by design. Every event of a submission carries its one emitter |
| `Scope` | What a key may do: `read`, `write`, `admin`, `execute`, text forms of the same names. A key holds a set; none implies another (D107) |
| `KeyOrigin` | How a key came to be: `Minted`, `Seed`, `Recovered` or `Created`. In core, since the control plane stores it and the interface lists it, and neither depends on the other |
| `Address` | Where an environment is, by name: `project/environment` while the single tenant is hidden. Derived from names, never stored, and never parsed into an ID: no `FromStr` (TEN-8) |
| `Secret` | A whole key's text. Implements none of `Debug`, `Display`, `Serialize` and `Clone`; `expose()` is its only read; zeroed on drop (TEN-3) |
| `KeyDigest` | SHA-256 of a key's whole text, in `ironflowx-authz`. Private bytes, no `PartialEq`, `AsRef` or `Deref`; `ct_eq` is its only comparison; `to_stored` and `from_stored`, its storage codec, are confined to `ironflowx-store` by a lint (TEN-4) |
| `KeyRecord` | What credentials need about a stored key: `{ id, env: EnvRef, scopes, digest, expires_at, expiry_recorded, revoked_at }`, `env` being the environment ID and token current when the key was made. `expired(now)` is the one expiry rule, which admission and `list_keys` both ask |
| `Grant` | What a verified key may do: its key ID, scopes, `EnvRef` and expiry, and `submit_as()`, the key's attribution, the only `SubmitAs::key` call, which clippy confines to the engine (D36). Only `verify` and `recheck` make one; never stored |

## Seams

| Seam | Adapters | Today |
|---|---|---|
| `Operations` | The engine (`Engine`) · the proto client (`Client`) | Both. The behaviors drive each |
| `Clock` | `HostClock` · `ManualClock`, which a test sets and steps, backwards too | Both in `ironflowx-cell`. The crash test and the behaviors on the engine use `ManualClock`. The host uses `HostClock` through `ironflowx-operations` |
| Timer driving | `Engine::drive_timers`, which a host runs · a test or an embedder calling `fire_due` | Both. `ironflowx-host`'s `serve` runs the driver; foundation's behaviors call `fire_due` on a `ManualClock`, but TMR-038, which serves its engine with `ironflowx-host` on the machine's clock (D180) |
| Control plane | SQLite · a shared database for clusters | SQLite only: hypothetical, so no trait |
| Ledger, event rules, credentials, door, generator | One adapter each | Module interfaces, not seams |

The segment log has a storage seam of its own, inside `segment-log-core`: all its file I/O goes through a storage trait, which is public only behind its `simulation` feature, off by default, so that a simulator can supply the storage ([Simulation](https://github.com/ironflowx/segment-log/blob/v0.4.1/docs/architecture/api.md#simulation)). `ironflowx-cell` does not turn that feature on and names nothing of it, so foundation does not reach the seam.

## Interfaces

Shapes, abridged. Each crate's full public API is its snapshot in [`public-api/`](../public-api/), which CI checks (D21).

The public `for_each_operation!` macro passes the operation table to a callback (D136).
`Operation`, its metadata, the HTTP door handlers, host `Logged` and the test adapters
expand from that table. `Engine`, `Client`, the `Operations` trait and the domain types
are hand-written (D53).

```rust
// ironflowx-proto. No dyn use; callers are generic over the trait.
trait Operations: Send + Sync {
    fn emit(&self, cx: &Call, req: EmitRequest) -> impl Future<Output = Result<EmitResponse, OpError>> + Send;
    fn emit_batch(&self, cx: &Call, req: EmitBatchRequest) -> impl Future<Output = Result<EmitBatchResponse, OpError>> + Send;
    fn get_event(&self, cx: &Call, req: GetEventRequest) -> impl Future<Output = Result<Event, OpError>> + Send;
    fn list_events(&self, cx: &Call, req: ListEventsRequest) -> impl Future<Output = Result<EventPage, OpError>> + Send;
    fn whoami(&self, cx: &Call, req: WhoamiRequest) -> impl Future<Output = Result<Whoami, OpError>> + Send;
    fn list_environments(&self, cx: &Call, req: ListEnvironmentsRequest) -> impl Future<Output = Result<Vec<Environment>, OpError>> + Send;
    fn create_key(&self, cx: &Call, req: CreateKeyRequest) -> impl Future<Output = Result<CreatedKey, OpError>> + Send;
    fn list_keys(&self, cx: &Call, req: ListKeysRequest) -> impl Future<Output = Result<KeyPage, OpError>> + Send;
    fn revoke_key(&self, cx: &Call, req: RevokeKeyRequest) -> impl Future<Output = Result<(), OpError>> + Send;
    // ... and one method like these per further row of the operation table: 27 in all, the function,
    // run and execution operations of Execution rules
}
enum Operation { Emit, EmitBatch, GetEvent, ListEvents, Whoami, ListEnvironments, CreateKey, ListKeys, RevokeKey,
                 PutFunction, GetFunction, ListFunctions, ForkRun, StartRun, GetRun, ListRuns, GetRunJournal,
                 ExplainRun, RelabelRun, ClaimRun, BeginStep, CompleteStep, FailStep, CompleteRun, FailRun,
                 Heartbeat, ReleaseRun }   // for_each_operation!'s rows, in its order; it is the source
impl Operation {
    const ALL: &'static [Operation];               // one per method of the trait, in the rows' order above
    const fn rpc(self) -> &'static str;            // "ironflowx.v1.EventService/Emit"
    const fn changes_state(self) -> bool;          // e.g., Emit, EmitBatch, CreateKey, RevokeKey
}
const fn required_scope(op: Operation) -> Option<Scope>;   // D37; None: any valid key
pub use ironflowx_core::limits;   // the size limits of what a request sends (D120)
// EmitRequest      { name: String, data: Option<Vec<u8>> /* one JSON value (D22); None stores null, or no bytes under a content type */,
//                    content_type: Option<ContentType> /* None: JSON; else text/event-stream (D138) */,
//                    metadata: Option<Vec<u8>> /* one JSON object */, version: Option<i64> /* None stores 1 */,
//                    idempotency_key: Option<String> /* None: no key */ }
// EmitResponse     { event_id: EventId, duplicate: bool }
// EmitBatchRequest { items: Vec<EmitRequest> }
// EmitBatchResponse{ items: Vec<Result<EmitResponse, OpError>> }  // one per input, in input order
// GetEventRequest  EventId(String) | IdempotencyKey(String)         // unknown selector value or malformed ID: NotFound
// Event            { event_id, name, data: Vec<u8> /* the bytes as sent */, content_type: Option<ContentType>, metadata: Option<Vec<u8>>, version: i64,
//                    idempotency_key: Option<String>, time: Timestamp, emitted_by: Emitter }
// ListEventsRequest{ limit: Option<NonZeroU32> /* None 20, above 200 clamps to 200 */, cursor: Option<String>, name: Option<String> }
// EventPage        { events: Vec<Event> /* newest first; data and metadata within 3 MiB, or one event (D73) */,
//                    next: Option<String> /* None on the last page, else continues after the last event */ }
// Call             Call::anonymous() | Call::with_key(Secret)   // the key as presented (D45); not Clone
//                  | Call::with_grant(impl Any + Send + Sync)   // only its maker reads it: the engine's embedder
//                                                               // grant (D121); grant() -> Option<&dyn Any>
// OpError          { kind: ErrorKind, message: String, hint: Option<String>, reason: Option<String> }   // see Errors
// Whoami           { key_id: Option<KeyId> /* None for an embedder's call */, scopes: BTreeSet<Scope>,
//                    environment: Address, expires_at: Option<Timestamp> }
// Environment      { env: EnvRef, name, address: Address, project_id: ProjectId, created_at: Timestamp }
// WhoamiRequest {} · ListEnvironmentsRequest {}   // no request takes an environment (LED-7)
// CreateKeyRequest { scopes: BTreeSet<Scope> /* empty: {read} */, expires_at: Option<Timestamp>, label: Option<String>, if_label_absent: bool }
// CreatedKey       { key: Secret /* returned once */, info: KeyInfo }   // no Clone or PartialEq; Debug prints no key
// KeyInfo          { key_id, label, scopes, origin: KeyOrigin /* core: Minted | Seed | Recovered | Created */,
//                    created_by: Option<Emitter> /* key:<key-id> or embedder:<name> */, created_at, expires_at,
//                    status: Active | Expired | Revoked }
// ListKeysRequest  { limit: Option<NonZeroU32> /* None 100, above 1,000 clamps */, cursor: Option<String>, label: Option<String> }
// KeyPage          { keys: Vec<KeyInfo> /* newest first, by seq */, next: Option<String> /* <token>.<seq> */ }
// RevokeKeyRequest { key_id: String }   // an ID that does not parse is NotFound

// ironflowx-proto, feature "client" (tokio): the proto client. It names no dependency's type.
impl Client {
    fn new(url: &str) -> Result<Client, InvalidUrl>;       // http://host[:port][/path], no user, query or fragment;
                                                           // https:// too with the feature "client-tls"
    fn with_timeout(self, timeout: Duration) -> Client;    // the most each call takes; a new client sets no end
}
impl Operations for Client { .. }   // sends Call's key as the Bearer key; Call::anonymous() sends none

// ironflowx-proto, feature "wire": the messages connectrpc-build generates from the protox-compiled set, and their mapping.
// Feature "server": also the generated service traits a door implements. Both expose buffa's and connectrpc's types, follow
// their 0.x versions and are left out of public-api/, which has the default features and `client`.
// These four for each operation, as for `create_key`:
impl TryFrom<wire::CreateKeyRequest> for CreateKeyRequest { type Error = OpError; }       // the door; Invalid on what the wire cannot carry
impl TryFrom<CreateKeyRequest> for wire::CreateKeyRequest { type Error = OpError; }       // the client; Invalid on the same
impl From<CreatedKey> for wire::CreateKeyResponse { }                                     // the door, and a CLI, to print it
impl TryFrom<wire::CreateKeyResponse> for CreatedKey { type Error = wire::Undecodable; }  // the client
impl From<&OpError> for wire::ErrorInfo { }
impl TryFrom<wire::ErrorInfo> for OpError { type Error = wire::Undecodable; }       // an unknown kind is no ErrorInfo
fn wire::connect_error(e: &OpError) -> ConnectError;        // feature "server": the kind's code, the message, ErrorInfo as a detail
fn wire::op_error(e: &ConnectError) -> Option<OpError>;     // the engine's own error, if the answer carries one
const wire::FILE_DESCRIPTOR_SET: &[u8];                     // the compiled proto, imports and custom options included

// ironflowx-doors; the router functions are behind the feature "http"
trait Readiness: Send + Sync { fn ready(&self) -> impl Future<Output = Result<(), WaitingOn>> + Send; }
// WaitingOn  Open | ControlPlane | Ledger
impl<O: Operations, R: Readiness> Slot<O, R> {              // Starting → Open → Draining → Closed
    const fn starting() -> Self;
    fn open(&self, operations: Arc<O>, readiness: R);       // once, while Starting
    fn drain(&self);                                       // can also stop from Starting
    fn close(&self);
}
fn router<O: Operations + 'static, R: Readiness + 'static>(slot: Arc<Slot<O, R>>) -> axum::Router;
fn rpc_routes<O: Operations + 'static, R: Readiness + 'static>(slot: Arc<Slot<O, R>>) -> axum::Router;
fn probe_routes<O: Operations + 'static, R: Readiness + 'static>(slot: Arc<Slot<O, R>>) -> axum::Router;

// ironflowx-host; both mount prefixes default to "/"
fn serve(engine: Engine, listener: std::net::TcpListener, router: axum::Router,
         mounts: Mounts<'_>, drain_timeout: Duration) -> io::Result<ServeHandle>;
impl ServeHandle {
    fn drain(&self);
    async fn close(self) -> io::Result<()>;
}

// ironflowx-codegen: build time only
fn generate(descriptor_set: &[u8], out_dir: &Path) -> Result<(), CodegenError>;   // writes out_dir/cli.rs; what it refuses: Proto

// ironflowx-operations also exports Fault, FireLimit, HostClock, LedgerState, OpenError, RecoverError, SeedState and StoreError.
fn is_bootstrapped(root: &Path) -> Result<bool, EngineError>;   // blocking; reads the bootstrap mark
fn check_emit(req: &EmitRequest) -> Result<(), OpError>;      // event rules' checks of one emit, without a submit (D120)
// These Engine methods use tokio.
impl Engine {
    async fn open(root: &Path, clock: impl Clock + Clone + Send + Sync + 'static, seed: Option<&Secret>)
        -> Result<Opened, EngineError>;
    async fn health(&self) -> Health;   // reads the control plane once (no key record), then the ledger's state; no key, not an operation
    fn faulted(&self) -> impl Future<Output = Fault> + Send + 'static;   // Ledger::faulted; no key, not an operation
    fn begin_drain(&self);   // new claims answer Unavailable with no read; waiting claims
                             // sample the drain before reading; a submitted claim returns any run
                             // the writer gives it. See Waiting (D113). A waiting read
                             // answers the run as it is (D186).
    async fn close(self);   // the ledger, then submitted control-plane work; then, on a blocking
                            // thread, the control plane's connection and last the root's lock
    async fn close_with_state(self) -> LedgerState;   // ledger state at the start of close
    async fn fire_due(&self, limit: FireLimit) -> Result<Fired, FireError>;   // not an operation (D171)
    async fn drive_timers(&self) -> Result<(), Fault>;   // the timer driver: Ok at a drain (D179)
}
// Each call is admitted first, with no cache; each submission is attributed to the calling key,
// from its grant, or to the embedder (TEN-6).
impl Operations for Engine { .. }
impl Engine {
    // Admin, no key, attributed embedder:<name>; admitted by any engine of this environment and
    // incarnation, as a key is; in process only (D121). Err for a name SubmitAs::embedder refuses.
    fn embedder_call(&self, name: &str) -> Result<Call, ParseError>;
}
// Opened      { engine: Engine,
//               minted: Option<Secret>,      // a bootstrapping open without a seed, or a finishing open that replaced a lost minted key
//               lost_secret: bool,           // a finishing open revoked a minted key whose secret no open returned
//               seed: Option<SeedState> }    // Current | Revoked; None when no seed was given
// Health      { control_plane: Ok | Failed, ledger: LedgerState }
// EngineError MalformedSeed | NotAnEngineRoot | Locked | Format | Orphaned | LedgerMissing | SeedConflict
//             | Ledger(OpenError) | Store(StoreError) | Io(io::Error)
fn recover_admin_key(root: &Path, clock: impl Clock) -> Result<Secret, RecoverError>; // host-only, blocking; not an operation
fn generate_seed() -> (KeyId, Secret);   // a seed for a host to deliver: it grants nothing until an engine takes it as a seed; panics if the OS random source fails
fn key_id(key: &Secret) -> Option<KeyId>;   // the presented key's ID, only if its whole format is valid; the key is not verified against an engine

// ironflowx-authz: pure, depends only on core. The engine passes in the random secret.
fn parse(raw: &Secret) -> Result<KeyParts, Malformed>;   // KeyParts { id: KeyId, digest: KeyDigest }
fn mint(id: KeyId, secret: [u8; 32]) -> (Secret, KeyDigest);
fn verify(parts: &KeyParts, record: Option<&KeyRecord>, env: &EnvRef, now: Timestamp) -> Result<Grant, Refused>;
fn recheck(record: &KeyRecord, env: &EnvRef, now: Timestamp) -> Result<Grant, Refused>;   // verify, without the secret
// Refused: one answer for every bad key; newly_expired() says to record the expiry (D42), never shapes the answer
// What the key stored under the seed's key ID makes of the seed: SeedState, Current or Revoked
fn verify_seed(seed: &KeyParts, record: &KeyRecord, origin: KeyOrigin, env: &EnvRef) -> Result<SeedState, SeedConflict>;
fn admit(grant: &Grant, required: Option<Scope>) -> Result<(), MissingScope>;   // MissingScope::scope() names it
fn may_create(creator: &Grant, scopes: &BTreeSet<Scope>, expires_at: Option<Timestamp>, label: Option<&str>,
              now: Timestamp) -> Result<(), CreateRefusal>;
// may_create's rules for a creator with every scope and no expiry: the embedding process (D121)
fn may_create_as_embedder(scopes: &BTreeSet<Scope>, expires_at: Option<Timestamp>, label: Option<&str>,
              now: Timestamp) -> Result<(), CreateRefusal>;

// ironflowx-store: blocking; async Engine methods call it under spawn_blocking.
// is_bootstrapped and recover_admin_key use the caller's thread.
// A write takes SQLite's write lock (BEGIN IMMEDIATE) first, then reads now from the clock it is given.
impl ControlPlane {
    fn open(path: &Path) -> Result<ControlPlane, StoreError>;               // creates the schema; refuses another format
    fn bootstrap_state(path: &Path) -> Result<BootstrapState, StoreError>;  // writes no row, may rebuild -shm; refuses another format
    // StoreError Format | Failed(String)
    // BootstrapState: NoFile | Unbootstrapped | Unmarked { env: EnvRef } | Marked { env: EnvRef }
    fn ensure_bootstrap(&self, b: &Bootstrap, clock: &dyn Clock) -> Result<(), StoreError>; // one transaction
    // Bootstrap { env: EnvRef, tenant: TenantId, project: ProjectId, key: KeyParts, by_seed: bool }
    fn undo_bootstrap(&self, env: &EnvRef) -> Result<(), StoreError>;       // one transaction; refuses once marked
    fn mark_ledger_created(&self, env: &EnvRef, clock: &dyn Clock) -> Result<(), StoreError>; // refuses once marked
    // One transaction: marks, refusing once marked; revokes the minted key, if any, and then stores `replacement` in its
    // place. Whether it revoked one
    fn finish_bootstrap(&self, env: &EnvRef, replacement: Option<&KeyParts>, clock: &dyn Clock) -> Result<bool, StoreError>;
    fn check_seed(path: &Path, env: &EnvRef, seed: &KeyParts) -> Result<(), SeedError>; // apply_seed's conflict rule, as bootstrap_state reads
    fn apply_seed(&self, env: &EnvRef, seed: &KeyParts, clock: &dyn Clock) -> Result<SeedState, SeedError>; // one transaction
    // SeedError Conflict | Store(StoreError)
    // Admission's one read: the key's record, then now, as one step no recorded expiry falls between
    fn lookup_key(&self, id: KeyId, env: &EnvRef, clock: &dyn Clock) -> Result<(Option<KeyRecord>, Timestamp), StoreError>;
    fn record_expiry(&self, env: &EnvRef, id: KeyId) -> Result<(), StoreError>;             // sets expiry_recorded, once
    // One transaction: reads a creating key's record again and checks it (recheck), then the request (may_create;
    // may_create_as_embedder for an embedder, which no record backs), then the label guard (if requested) and that fewer than
    // `cap` created keys hold a slot. A key's creator is stored by its bare ID, an embedder as embedder:<name>
    fn insert_key(&self, env: &EnvRef, new: NewKey, creator: &Emitter, clock: &dyn Clock, cap: u32)
        -> Result<KeyRow, KeyChangeError>;
    // One transaction: refuses unless the bootstrap is marked, then inserts an admin key of origin `Recovered`
    fn insert_recovered(&self, key: &KeyParts, clock: &dyn Clock) -> Result<(), RecoverError>;
    // RecoverError NotReady | Store(StoreError), re-exported by ironflowx-operations
    // One transaction: reads `by`'s record again and checks it (recheck), then sets revoked_at once; the row stays
    // A revoking key is read again and checked; an embedder is not. Stores no revoker
    fn revoke_key(&self, env: &EnvRef, id: KeyId, by: &Emitter, clock: &dyn Clock) -> Result<(), KeyChangeError>;
    fn list_keys(&self, env: &EnvRef, before_seq: Option<u64>, limit: u32, label: Option<&str>) -> Result<Vec<KeyRow>, StoreError>; // newest first
    // NewKey { id, digest, scopes, label, expires_at, if_label_absent }
    // KeyRow { seq, record: KeyRecord, origin: KeyOrigin, created_by: Option<Emitter>, label, created_at }
    // KeyChangeError Caller | Refused(CreateRefusal) | LabelRequired | LabelHeld | Full | NotFound | Store(StoreError)
    fn environment(&self, env: &EnvRef) -> Result<EnvironmentRecord, StoreError>;
}

// ironflowx-cell (tokio). Re-exports Emit, Event, EventPage, ItemOutcome, Refusal and events' Submission as
// EventSubmission, the event types its API names (D83), and Command, Definition, Function, Run, Status, Claim,
// Begun, RunEnd, RunError, ListedError, FunctionPage, Origin, RunFilter, RunPage, RunSummary, JournalPage, JournalEntry,
// JournalKind, Explanation, Reason, QueuedBecause, Next and execution's Outcome as ExecutionOutcome, the execution types it names
// Submission Events(EventSubmission) | Execution(Command)
impl Ledger {
    // open, get_event, list_events and close panic outside a tokio runtime; open and close also on one that has shut down, and close drops the ledger then
    async fn open(dir: &Path, env: EnvRef, clock: impl Clock + Send + 'static) -> Result<Ledger, OpenError>;
    // As open, on the calling thread, outside a runtime too
    fn open_blocking(dir: &Path, env: EnvRef, clock: impl Clock + Send + 'static) -> Result<Ledger, OpenError>;
    // As open_blocking, but Missing for a directory that is missing, or whose log is missing, empty or begins with a record of events; creates neither
    fn open_existing_blocking(dir: &Path, env: EnvRef, clock: impl Clock + Send + 'static) -> Result<Ledger, OpenError>;
    async fn submit(&self, sub: Submission, by: SubmitAs) -> Result<Committed, SubmitError>;   // trusts `by` (D36)
    // Each runs its rule module's query of the same name once the read store holds every acknowledged write; a query that panics fails the ledger
    async fn get_event(&self, id: &str) -> Result<Event, ReadError>;   // Refused(NotFound) for an unknown or malformed ID
    async fn get_event_by_key(&self, key: &str) -> Result<Event, ReadError>;  // Refused(NotFound) for an unknown key
    async fn list_events(&self, limit: Option<NonZeroU32>, cursor: Option<&str>, name: Option<&str>) -> Result<EventPage, ReadError>;   // this ledger's token checks the cursor
    async fn get_function(&self, name: &str) -> Result<Function, ReadError>;   // Refused(NotFound) for an unknown name
    async fn list_functions(&self, limit: Option<NonZeroU32>, cursor: Option<&str>) -> Result<FunctionPage, ReadError>;   // as list_events
    async fn get_run(&self, id: &str) -> Result<Run, ReadError>;   // Refused(NotFound) for an unknown or malformed ID
    async fn list_runs(&self, filter: RunFilter, limit: Option<NonZeroU32>, cursor: Option<&str>) -> Result<RunPage, ReadError>;   // as list_events
    async fn get_run_journal(&self, id: &str, position: Option<u32>, limit: Option<NonZeroU32>, cursor: Option<&str>) -> Result<JournalPage, ReadError>;   // as list_events; Refused(NotFound) as get_run
    async fn explain(&self, id: &str) -> Result<(Explanation, Timestamp), ReadError>;   // one snapshot; now is the later of its last record and the open's clock read after it, and the open time a claim reads
    fn changes(&self) -> Changes;   // changed() resolves once each commit is folded and from a failure on, never after a close; taken before a read, it misses nothing after that read's snapshot
    // When a run `claim` may take is due, in the read store as it is (it waits for no fold): Some(ZERO) now, Some(d) in d, None when no run of its pairs is queued or running.
    // execution's claim_pairs, the read store's earliest due time of those pairs (for a running run, the later of its lease deadline and open time plus lease length, saturating), then the caller's `clock` (D126) read after the snapshot:
    // now is the later of it and the snapshot's last record (D7); a distance is the clock's, since event time stands still behind that record
    async fn claimable(&self, claim: &Command, clock: &(dyn Clock + Sync)) -> Result<Option<Duration>, ReadError>;   // Refused(Invalid) as a submission's
    async fn next_deadline(&self) -> Result<(Option<Timestamp>, Timestamp), ReadError>;   // the earliest effective deadline pending, a run's or a step's that counts, and the event time it read at (D179)
    fn env(&self) -> EnvRef;
    fn state(&self) -> LedgerState;   // Open | Unavailable
    fn faulted(&self) -> impl Future<Output = Fault> + Send + 'static;   // resolves once, when the ledger fails; a close is no fault
    async fn close(self);   // finishes queued submissions and the fold, then releases the directory lock
    async fn close_with_state(self) -> LedgerState;   // orders the start of close with fault publication
}
fn new_env_ref() -> EnvRef;   // a fresh UUIDv7 ID and a 128-bit token from the OS random source
// Committed   { outcome: Outcome }
// Outcome     Events(Vec<ItemOutcome>) | Execution(ExecutionOutcome)   // events: one per item, in input order
// ItemOutcome New(EventId) | Duplicate(EventId) | Refused(Refusal)   // Refused only inside a batch
// SubmitError Refused(Refusal) | Unknown | Unavailable              // Refused: a single emit, a whole batch, or a command
// ReadError   Refused(Refusal) | Unavailable                        // a read-store failure fails the ledger
// SubmitError, ReadError and Refusal are std errors; Display shows a refusal's message. No error has a source(): Display shows the inner error (D84)

// ironflowx-events: pure. `fresh` yields one event ID per new event, minted by the writer.
fn decide<V: EventsView>(view: &V, sub: &Submission, now: SequencedTime,
          fresh: &mut impl Iterator<Item = EventId>) -> Result<Decision, Error<V::Error>>;
fn check_emit(emit: &Emit) -> Result<(), Refusal>;   // decide's item rules for one emit, which is all a single emit meets
fn check_emit_ref(emit: EmitRef<'_>) -> Result<(), Refusal>;   // the same rules of borrowed fields, which check_emit runs, and the engine's check_emit, so it clones no request
// EngineEvent RunCompleted { run_id, function, code } | RunFailed { run_id, function, code, error_code, error_message }
fn engine_event(event: EngineEvent) -> EngineEmit;   // EngineEmit is opaque: nothing else makes one; only execution rules call it (RUN-14)
fn sequence<V: EventsView>(view: &V, emits: Vec<EngineEmit>,
          fresh: &mut impl Iterator<Item = EventId>) -> Result<Vec<NewEvent>, Error<V::Error>>;   // after every stored event, in order
// Refusal: kind(), message(), hint() -> Option<&str>, with_hint(hint) -> Refusal, reason() -> Option<&'static str>,
// with_reason(reason) -> Refusal (D134); made by invalid(m), not_found(m),
// conflict(m), resource_exhausted(m): no constructor takes an ErrorKind, so a rule cannot answer a ledger's or
// admission's kind
fn check_name(name: &str) -> Result<(), Refusal>;   // an event name's rules, which execution rules apply to a trigger
fn check_value(what: &str, value: &[u8], max: usize) -> Result<(), Refusal>;   // event data's JSON rules under another name and limit
fn check_key(what: &str, key: &str) -> Result<(), Refusal>;   // an idempotency key's rules, an event's or a start's
fn fold<T: EventTables>(tx: &mut T, record: &Record, emitted_by: &Emitter) -> Result<(), T::Error>;
fn get_event<V: EventsView>(view: &V, id: &str) -> Result<Event, Error<V::Error>>;
fn get_event_by_key<V: EventsView>(view: &V, key: &str) -> Result<Event, Error<V::Error>>;
fn list_events<V: EventsView>(view: &V, token: IncarnationToken, limit: Option<NonZeroU32>,
          cursor: Option<&str>, name: Option<&str>) -> Result<EventPage, Error<V::Error>>;
// EventsView also has event_by_key, last_sequence and event.
// The budget is asked about each match in turn, before it is loaded; the first it refuses ends the read
fn EventsView::events_before(&self, before: Option<u64>, name: Option<&str>, budget: &mut PageBudget) -> Result<Vec<Event>, Self::Error>;
fn PageBudget::new(limit: Option<NonZeroU32>) -> PageBudget;   // 20, at most 200; list_events and get_run_journal make one
fn PageBudget::take(&mut self, bytes: usize) -> bool;   // false past the limit or 3 MiB, but for the first item; and every later one
fn PageBudget::refused(&self) -> bool;   // an item is left after the page
// Error<E> Refused(Refusal) | Store(E)   // E: the view's own read error

// ironflowx-execution: pure. The writer supplies Draws: one ID per new run and one jitter draw per retry.
fn decide<V: ExecutionView>(view: &V, cmd: &Command, by: &Emitter, now: SequencedTime,
          opened: SequencedTime, draws: Draws)
    -> Result<Decision, Error<V::Error>>;   // Error and Refusal are event rules', re-exported; opened: the open's time (Opening)
// Command PutFunction(Definition) | StartRun { function, input, idempotency_key }
//       | Fork { run_id, from_step, code, idempotency_key } | Claim { functions, lease_seconds, wait_seconds }
//       | BeginStep { lease, position, name, once, input, sleep_seconds, sleep_until, timeout_seconds }   // a sleep sends one of the two sleep fields and none of once, input or timeout_seconds (D166, D172)
//       | CompleteStep { lease, position, output }
//       | FailStep { lease, position, code, message, final_failure, retry_after_seconds }
//       | FailRun { lease, failed_step, code, message, final_failure, retry_after_seconds }
//       | Complete { lease, steps, output } | Heartbeat { leases } | Release { lease }
//       | Relabel { run, code, if_unheld }   // a lease and a name@code pair stay text
//       | Fire { limit: FireLimit }   // 1 to 500; the engine's fire_due submits it as SubmitAs::engine() (D171)
// Decision::into_parts() -> (Outcome, Vec<Entry>, Vec<EngineEmit>)   // the ledger sequences the events into the same record
// Entry FunctionPut(Definition) | RunCreated { run, sequence, function, code, origin }
//     | RunForked { run, sequence, function, code, source, origins }
//     | Claimed { run, execution, lease_until } | LeaseRenewed { run, lease_until }   // fold: length = deadline - time; Claimed's rounded up, clamped to 10–900 s (D127)
//     | LeaseLost { run, lost_leases } | Released { run }
//     | StepBegan { run, position, name, once, input, execution }   // again for a step left open: only execution changes
//     | StepCompleted { run, position, output } | StepFailed { run, position, error }   // a final failure, the step's outcome
//     | RetryScheduled { run, error, due_at } | TerminalFailureReported { run, body }
//     | RunRelabelled { run, from, to, ended }   // ended: it was running, and its execution is over
//     | RunCompleted(RunCompleted) | RunFailed(RunFailed)   // private fields: only decide makes one, with its end event (RUN-2)
// RunError { code: Option<String>, message, step: Option<StepRef { position, name }> }; RunEnd { run, status, error }
//     | StartKey { key, run }   // after the RunCreated of a keyed start or the RunForked of a keyed fork, in its record (D102, D160)
//     | FunctionTimeouts { function, step, run }   // kind 23, after its FunctionPut (D170, D174)
//     | RunDeadline { run, deadline }   // kind 24, after its RunCreated or RunForked (D170, D177)
//     | StepDeadline { run, position, deadline }   // kind 25, after its StepBegan (D174)
//     | SleepScheduled { run, position, due_at }   // kind 26, after its StepBegan; ends the execution (D169)
//     // each a companion in the record of the entry it adds to; companions_paired(entries) says a record pairs them
// Stored: an entry as a record holds it; From<Entry>, compared with an Entry, and nothing turns one back
// Origin<E = EventId> Event(E) | Input(Vec<u8>)   // a run's: its event's ID (D101) or a start's input; a Claim's carries the Event whole
fn trigger<V: ExecutionView>(view: &V, events: &[NewEvent], now: SequencedTime, draws: Draws) -> Result<Vec<Entry>, Error<V::Error>>;
    // an emit's runs, in its decision: per new event in order, one RunCreated per function its name triggers, in name order (D100)
fn fold<T: ExecutionTables>(tables: &mut T, entries: &[Stored], time: Timestamp, by: &Emitter) -> Result<(), T::Error>;
    // a record's execution entries, in order, each with its journal row (The journal, below)
fn get_function<V: ExecutionView>(view: &V, name: &str) -> Result<Function, Error<V::Error>>;
fn list_functions<V: ExecutionView>(view: &V, token: IncarnationToken, limit: Option<NonZeroU32>,
          cursor: Option<&str>) -> Result<FunctionPage, Error<V::Error>>;   // FunctionPage { functions, next }
fn get_run<V: ExecutionView>(view: &V, id: &str) -> Result<Run, Error<V::Error>>;
fn run_wait(seen_journal_length: Option<u32>, wait_seconds: Option<u32>) -> Result<Option<RunWait>, Refusal>;   // the wait a read of a run asks for, RunWait { seen, seconds }: None, for no wait_seconds or 0, answers at once;
    // Invalid for seconds outside a claim's range, and for a wait that names no journal length (reason wait_without_seen_journal_length)
fn list_runs<V: ExecutionView>(view: &V, token: IncarnationToken, filter: &RunFilter, limit: Option<NonZeroU32>,
          cursor: Option<&str>) -> Result<RunPage, Error<V::Error>>;   // RunPage { runs: Vec<RunSummary>, next }
// RunFilter { function, code, status, event_id }: each set one must match; the function and event ID as text;
// a code label keeps a label's rules (Invalid, checked after the cursor) and matches the runs on it now
// RunSummary: a run as ListRuns answers it (Execution rules), and its sequence, which the cursor names: its error a ListedError { code, step }, its event's ID or none
fn get_run_journal<V: ExecutionView>(view: &V, token: IncarnationToken, id: &str, position: Option<u32>,
          limit: Option<NonZeroU32>, cursor: Option<&str>) -> Result<JournalPage, Error<V::Error>>;   // JournalPage { entries, next }
// JournalEntry::payload_bytes: what a journal page's 3 MiB counts of an entry: its input, its output, or its error's code and message
fn explain<V: ExecutionView>(view: &V, id: &str, now: SequencedTime, opened: SequencedTime) -> Result<Explanation, Error<V::Error>>;   // NotFound as get_run
// Explanation { run, status, code, reason: Reason, forked_from: Option<ForkSource>, deadline: Option<Timestamp>, next: Vec<Next> }; Reason, one variant per reason with its facts; Next { operation, request, scope, effect }
fn replay(run: RunId, entries: impl IntoIterator<Item = JournalEntry>) -> Option<Run>;   // None unless it begins with `created` or a fork's `forked`; sequence 0, which no entry holds
fn claim_pairs(claim: &Command) -> Result<Vec<(String, String)>, Refusal>;   // a claim's pairs, checked as decide checks the claim
fn due<V: ExecutionView>(view: &V, now: Timestamp, opened: Timestamp, limit: FireLimit) -> Result<Vec<Due>, Error<V::Error>>;
    // the timeouts a fire at now takes, earliest effective deadline first, then run ID; Due Run { run, deadline } | Step { run, position, effective } (D171, D175); none whose run's journal has no room for it (D188)
fn next_due<V: ExecutionView>(view: &V, now: Timestamp, opened: Timestamp) -> Result<Option<Timestamp>, Error<V::Error>>;   // the earliest deadline a fire would still take, passed or not: Ledger::next_deadline's answer
// ENGINE_RESERVE: u32, the journal numbers a caller's call leaves to the engine in a live run (D188)
fn step_due_at(deadline: Timestamp, lease_seconds: u32, opened: Timestamp) -> Timestamp;   // a step's effective deadline: the later of its deadline and the open plus its lease length (T9)
// Outcome::Fired { fired, next_due } answers a Fire: how many timeouts it fired, run timeouts that failed a run and step timeouts that failed an attempt, and the earliest deadline still pending
fn encode(entry: &Stored, out: &mut Vec<u8>);   // led by its kind, 1 to 19, or 21 to 26; a kind's fields never change
fn decode(bytes: &mut &[u8]) -> Option<Stored>;   // a decoded RunCompleted joins no decision
// ExecutionView: function, triggered_by(event, other_than), function_count, functions_after(after, limit), run,
// recorded_origin(run, position), step (one the run counts: none is the store's failure), triggered(event) -> (name, code, run timeout) in name order (a creation's deadline comes from the third, D170),
// run_event(id) (the event a run names: none is the store's failure), last_run_sequence,
// claimable(pairs, now, opened, skip)   // MAX_LEASE_SECONDS: 900
// started(key) (the run a start's or a fork's key names, and its function: a key without its run is the store's failure),
// runs_before(function, code, status, event, before, limit) (newest first),
// held(function, code, now, opened) (how many runs of the pair are running with a lease a claim may not take),
// queued_because(run) (the latest entry that left the run queued: none is the store's failure),
// journal_length(run) (the number of the run's last journal entry: none is the store's failure),
// journal_rows(run, position, after, budget) (by number; with a position, that step's rows, each after the latest claim before it not yet read; each row
//   but such a claim asked of the budget by its payload's length before it is read, until it refuses one),
// journal_before(run, through, positions) (the latest claim's execution, the body failures, and each asked step's failures by code),
// deadlines(limit) (runs not ended with a deadline, earliest first), step_deadlines(now, opened, limit) (the step deadlines that count, by effective deadline)
// ExecutionTables: put_function, create_run, create_fork, carry_step, claim, renew, lose_lease, release, begin_step, complete_step,
// fail_step(run, position, error, counts), retry(run, error, due_at, target), terminal_failure_reported,
// complete_run, fail_run, start_key, journal(run, at, by, recorded), relabel(run, code, ended),
// sleep(run, position, due_at), set_run_timeout, set_step_timeout, set_deadline(run, deadline), set_step_deadline(run, position, deadline),
// time_out(run)   // a second outcome for a step, or a second deadline for a run, is the store's error (RUN-3, TMR-6)
```

## Event rules

`decide` runs in this order; steps 1 to 3, every check on the request, run before the idempotency lookup (D5):

1. **Batch count:** more than 100 items refuses the whole batch.
2. **Item rules**, below, per item. A breach refuses the emit, or that batch item, as `Invalid`.
3. **Batch bytes:** the data and metadata of the items that passed step 2, as sent, total at most 4 MiB; else the whole batch is refused.
4. **Idempotency lookup**, in input order. A key seen earlier in the same batch counts (EVT-022).
5. **IDs:** one drawn from `fresh` per new event.

| Field | Rule | Scenarios |
|---|---|---|
| Name | 1–256 bytes of UTF-8 (bytes, not characters) | EVT-010, EVT-011, EVT-012 |
| Name | Segments split on `.`; none empty. No Unicode whitespace (`char::is_whitespace`), no control character (`char::is_control`) | EVT-011, EVT-012 |
| Name | Owned, so refused, in exact case: `ironflowx`, `ironflowx.…`, `$system`, `$system.…` | EVT-012, EVT-013 |
| Data | Absent stores `null`. Otherwise one JSON value of at most 524,288 bytes as sent, stored and returned as those bytes | EVT-003, EVT-004, EVT-017, EVT-039 |
| Content type | Absent: the data is JSON, under the rules above and below. `text/event-stream` (D138): the data, absent stores none, is at most 524,288 bytes as sent of valid UTF-8 without NUL, stored and returned as those bytes, and no JSON rule, `$redacted` included, applies to it; nothing reads inside it. Metadata is JSON either way. Through a door, any other text, `application/json` included, refuses the request whole as `Invalid`, before the key is read (`content_type_unknown`; D74) | EVT-070–072 |
| Data without a content type, metadata | Valid UTF-8. Nested at most 127 deep; no number outside `f64` range; no key repeated in one object at any depth, comparing keys after unescaping; no NUL in any key or string after unescaping; no unpaired surrogate escape | EVT-016, EVT-039 |
| Data without a content type | A top-level object key `$redacted`, whatever its value, is refused; nested ones are accepted | EVT-014, EVT-015 |
| Metadata | Absent, or a JSON object of at most 65,536 bytes as sent | EVT-016, EVT-038 |
| Version | Absent stores 1; otherwise 1 to 2,147,483,647 | EVT-002, EVT-008, EVT-009 |
| Idempotency key | Absent means no key; otherwise 1–256 bytes, no NUL. One key per environment, across names, for as long as its event exists | EVT-030–037 |
| Batch | An empty batch answers with no results | EVT-023 |

The byte limits above, a batch's 100 events and 4 MiB, a key's label (0–128 bytes) and an embedder's name (1–128 bytes) are constants in `ironflowx_core::limits`, their one home in code, which `ironflowx-proto` re-exports (D120): `MAX_EVENT_NAME_BYTES`, `MAX_DATA_BYTES`, `MAX_METADATA_BYTES`, `MAX_IDEMPOTENCY_KEY_BYTES`, `MAX_BATCH_EVENTS`, `MAX_BATCH_BYTES`, `MAX_KEY_LABEL_BYTES`, `MAX_EMBEDDER_NAME_BYTES`, and the wire's 16 MiB ([Wire](#wire), "Size"), `MAX_MESSAGE_BYTES`, which `wire::MAX_MESSAGE` names too. A door and a CLI reach them without linking a rule crate (SRV-1). The proto's summaries, which a CLI shows, state no limit: a proto cannot read a Rust constant. A page's 20, 200 and 3 MiB stay in event rules: they bound an answer, not what a caller sends. The names the engine owns are `ironflowx_events::OWNED_ROOTS`, which `check_name` reads (D104).

A repeated JSON key is refused as `Invalid`, with a message of the form `event data is invalid: repeated key at line L column C` (`event metadata is invalid: …` for metadata), at any depth and even when the two spellings differ only in escapes. A repeated key has no portable meaning, so JSON with one cannot be stored as event data. A recorder that must keep such a body byte for byte stores it as a JSON string instead, such as `{"raw":"{\"a\":1,\"a\":2}"}`, or, for a streamed response, as `text/event-stream` data, which no JSON rule reads (D138). `application/octet-stream` is not built: the JSON codec would send its bytes as base64.

If a build turns on `serde_json`'s `arbitrary_precision` feature, which Cargo's feature unification can do from any crate in the embedder's graph, an object whose first key is `$serde_json::private::Number` is read as a number and so may be refused. A default build reads that key like any other. A door, or the CLI's `--json`, in such a build also refuses a JSON `limit` or `version` written with a fraction or an exponent (`5.0`, `1e0`), which a default build reads as the nearest `f64`, so a fraction too fine for one is lost. CI runs the event-rule tests in both builds, and the CLI's own: what it prints of an event is read the same in either.

### The engine's own events

The engine appends two events of its own, whose names are owned, so `decide` refuses them from every client, in an emit or a batch, as it refuses any owned name (D118): `ironflowx.run.completed` and `ironflowx.run.failed`. `engine_event` makes one from an `EngineEvent` and returns an `EngineEmit`, an opaque value that no client value converts into and nothing else constructs (compile-fail doctests on `EngineEmit`). Clippy `disallowed-methods` bans `engine_event` in every crate but `ironflowx-execution` (RUN-14). `ironflowx-events` carries the ban too, through core's file: its library forbids the lint, so it cannot call `engine_event` itself, and its tests' one helper expects it. `ci/clippy-bans.sh` checks every `clippy.toml` and `.clippy.toml` carries the ban outside a comment; `ci/no-engine-event.sh` backs it up by name in every Rust and Markdown file of the repository, doctests, `.rs` files it includes and code behind an off feature included, outside `ironflowx-events`, `ironflowx-execution`, the docs, `CHANGELOG.md`, `ci/README.md` and `ci/fixtures`, refusing a `doc =` value it cannot read and following an `include!` or `#[path]` into the file it loads (D191); `ci/purity.sh` proves both on fixtures.

An engine event has version 1, no metadata and no idempotency key. Its data begins with `run_id`, `function` and `code` in that order. `function`, `code` and the values inside the failure event's error object are JSON strings escaped by `serde_json`; `run_id` is the run ID's canonical text, which holds nothing to escape. A failed run's event has an error object with `message` and, when present, `code`. It holds no output. Error codes that begin with `ironflowx.` are the engine's own (D111). `sequence` gives engine events the next event sequences after every stored event, in order, one ID from `fresh` each, the sequences a client's events take. Their data meets event data's rules (no NUL, at most 524,288 bytes), or all of them are refused as an emit of that data would be, before anything is read or drawn. Execution rules check the values they put in one: a function name and a code label are `[A-Za-z0-9._-]`, so hold no NUL (LED-3, LED-4, LED-5 extended); this holds whatever they check. For none it reads nothing and draws no ID, and past the last sequence it refuses, as `decide` does. The record's time and attribution are the ledger's, as for an emit. `CompleteRun` appends `ironflowx.run.completed` in the record that completes the run, attributed as that record ([Execution rules](#execution-rules)); A run failure appends `ironflowx.run.failed`, with the run's error and attribution from the record that failed it.

A refusal may carry a hint (`Refusal::hint`; `with_hint` adds one), which the engine copies into `OpError::hint`, and the wire carries as any other ([Errors](#errors)). No event rule gives one yet; execution rules give one with each `Conflict`, but an ended run's when its journal has no room for the fork that hint offers (D188). A rule builds a refusal with `Refusal::invalid`, `not_found`, `conflict` or `resource_exhausted`, and travels as `SubmitError::Refused` or `ReadError::Refused` to the engine's one mapping to `OpError`, which copies the hint and the reason.

`GetEvent` reads by event ID or by the exact idempotency key in the calling key's environment. The wire requires exactly one of `event_id` and `idempotency_key`. Both or neither returns `Invalid`. An unknown key and an unknown or malformed ID return `NotFound`. The ledger resolves the idempotency key and reads its event under the same read-store lock.

`ListEvents` can match an exact case-sensitive `name`. A missing name lists all events. The read store indexes name and sequence and considers only matches for the page's count, byte budget and continuation. Reopening a read store creates the index if needed. A cursor records a position independent of the filter, so a caller repeats the same name with `next` to continue the same filtered list.

A list query, not `decide`, checks the cursor: a token that does not decode, or names another incarnation, is `Invalid` (EVT-045, EVT-055). A cursor encodes the incarnation token and the last event sequence returned, and stays valid across reopen. A page lists the events older than the cursor's sequence, whether or not an event has that sequence, so a cursor past every sequence lists from the newest. It is an encoding, not a signature: a forged one is not detected.

A page holds 20 events unless asked otherwise, at most 200, and stops before its data and metadata, as stored, would pass 3 MiB; exactly 3 MiB fits. It holds at least one event if any is left, so a larger event is a page of its own (D73). `next` continues after the last event whichever limit ended the page, and only the last page has none, so a page shorter than its limit is not necessarily the last. Names, keys and the other fields do not count. The read stops with the page: the read store loads no event past it. Of the event that ended the page it takes the size, for which SQLite reads the way to its row and none of its overflow pages, and it asks for no older one.

## Execution rules

A function is a definition in the ledger; a run is one durable invocation of it; an executor claims a run and asks the engine about each step. The operation table describes the protocol; what a client must do with each answer is in [`protocol.md`](protocol.md). `examples/embed`'s reference executor loop, [`src/executor.rs`](../examples/embed/src/executor.rs), runs the protocol from the app's own process, and its `executor` binary, [`src/bin/executor.rs`](../examples/embed/src/bin/executor.rs), makes each case it handles happen (D189). [Invariants](invariants.md) names the engine and door tests for request limits, repeats after lost replies, and waiting claims that take retries.

| Operation | Scope | Does |
|---|---|---|
| `PutFunction` | `write` | Puts a definition by the rules of [Functions](#functions). It replaces the whole definition; an identical one appends nothing and answers `changed: false`, whatever the caps say |
| `GetFunction` | `read` | The function as put, with `put_at` and `put_by`, the record's time and attribution. An unknown name is `NotFound`, `function not found` |
| `ListFunctions` | `read` | A page of functions in name order, each as `GetFunction` reads it: 20 when no limit is asked, at most 200. Its cursor is `<incarnation token>.<last name>`, an encoding, not a signature, of the events cursor's form: an events cursor reads as a functions cursor after the name that is its sequence, and a functions cursor as an events cursor only when its name is a sequence as an events cursor writes it; it is checked as an events cursor is: one that does not decode, or names another incarnation, is `Invalid`, `invalid cursor`. It stays valid across a reopen and a rebuilt `read.db`, and a page goes on after its name whatever is put since. Only the last page lacks `next`, also when it is full |
| `StartRun` | `write` | Creates a run of the function, with its `input` and an optional `idempotency_key`, by the rules of [Starting a run](#starting-a-run): `queued`, due at once, with the function's code label at that moment (D88) and the next run sequence. It answers the run's ID and `duplicate`, true when the key had started or forked that run already |
| `GetRun` | `read` | The run: its function and code label, status, its event's ID or its input, creation, due time while queued, execution number, lease deadline while running, steps begun and the open one's name, the run's deadline when its function had a run timeout (`deadline`), the open step's deadline while its current execution holds it (`step_deadline`), body failures, leases lost in a row, the last error with the step it names, its output once completed and its end once it has ended, the run and step a fork was made from (`forked_from`), and its journal length, the number of its last journal entry (`journal_length`). An unknown or malformed ID is `NotFound`, `run not found`. With `wait_seconds` (a claim's range; absent or 0 answers at once) and `seen_journal_length`, it waits for the run to change (Waiting for a run, below) |
| `ListRuns` | `read` | A page of runs, newest first by run sequence, each as `GetRun` reads it less its input, its output, its error's message, its two deadlines, the run's and the open step's, its fork's source and its journal length (`RunSummary`, whose `error` is a `ListedError`: its code when it has one, and the step it names; a run with an error lists one, `{}` when it has neither, and a run with none lists none), filtered by `function`, `code`, `status` and `event_id`: a run is listed when it matches each one that is set (D115, D139). `code` keeps the runs on that label now. A function, a code label or an event ID that names nothing, or an event ID that does not parse, lists none, an empty page; a status that is not one of the four is `Invalid`, and so is a code label outside a label's rules, with a put's message and no reason, checked after the cursor. An engine from before `code` ignores it (D79) and lists every label: the client refuses a page by code label that holds a run on another label as `Unavailable`, `the engine listed a run on another code label than the one asked for`, with the hint `an engine from before ListRuns' code ignores it: upgrade it`. A page from such an engine whose runs all happen to be on the label asked for is taken: for a valid `code`, its runs are the same as the filtered page's, the newest of a larger list, but it can carry a `next` where the filtered page has none, and a page after it can be refused, ending the walk. A malformed `code`, which an upgraded engine refuses as `Invalid`, lists every label there: an empty page when there are no runs, else most likely a refused one. So engines are upgraded before callers filter by label (D139). 20 when no limit is asked, at most 200. Its cursor is `<incarnation token>.<last run sequence>`, the events cursor's form, so one reads as the other; the engine checks it first, as it does an events cursor: one that does not decode, or names another incarnation, is `Invalid`, `invalid cursor`, whatever the filters. Through a door, a request the wire cannot carry is refused before the engine sees it ([Proto](#proto)). It stays valid across a reopen and a rebuilt `read.db`, and a page goes on below its sequence whatever is created since. Only the last page lacks `next`, also when it is full. A page reads through one index, of its most selective filters: an event ID's; else a function's, with its status if one is set; else a code label's (`runs_by_code`, `runs_by_code_status`), with its status if one is set; else a status's. A listed error is its code and the step it names, as `GetRun`'s error records them; the read store tells an error by its message, which a list does not read |
| `ForkRun` | `write` | Creates a run of the source's function, carrying the recorded steps before `from_step`, with an optional `idempotency_key` in `StartRun`'s key space. Returns its run ID and `duplicate`, true when the key had made that run already. See [Forking a run](#forking-a-run). |
| `GetRunJournal` | `read` | A page of the run's journal, oldest first, each entry with its number, `at`, `by` and its kind's fields; with `position`, only that step's entries; `limit` and `cursor` as `ListEvents` ([The journal](#the-journal)). An unknown or malformed ID is `NotFound`, `run not found`. A read appends nothing (OPR-3) |
| `RelabelRun` | `write` | Changes the code label of a run that has not ended, by the rules of [Relabel](#relabel), and answers the run as `GetRun` reads it and `changed`, false when it was on that label already. An ended run is `Conflict` whatever the label; a live run already on it answers `changed: false`. `if_unheld` refuses a change of label while an execution holds the run |
| `ExplainRun` | `read` | Why the run is where it is: one reason, its facts and the operations that would move it ([Explain](#explain)). An unknown run ID, or one that does not parse, is `NotFound`, `run not found`. A read appends nothing |
| `ClaimRun` | `execute` | Names 1–100 different `name@code` pairs and takes at most one run of them: `queued` and due, or `running` with a lease whose deadline, and the open's time plus the lease's length, have both been reached (Opening, below); the earliest due first, a lapsed lease due at the later of the two, then the first created (RUN-7). The execution number goes up by one, the status becomes `running`, and the lease runs `lease_seconds` (10–900, 60 when absent), held by the calling key. The claim carries the run's event whole, as `GetEvent` reads it, or a started run's input (D101), with the lease, its deadline (`lease_until`) and `renew_after_seconds`, a third of the lease's length in whole seconds, which is how often its executor renews. Taking a `running` run counts one lost lease; the tenth in a row fails the run instead (below), and the claim goes on to the next run in the same record, until it takes one, finds no other, or has failed 100 and takes none. It waits up to `wait_seconds` (0–20, 20 when absent) for one to be claimable (below), and goes on waiting after a record that took none. No run taken by the end: no claim. A claim that met no due run appended nothing; one that failed runs appended their failures |
| `BeginStep` | `execute` | Asks about step `position` of the claimed run (below): `run { attempt, timeout_at }`, `completed { output }`, `failed { error }` or `ended { run }`; with `sleep_seconds` or `sleep_until`, also `sleeping { due_at }` ([Sleep](#sleep)) |
| `CompleteStep` | `execute` | Records the open step's output, begun by this execution; a step that has an outcome answers it, `completed { output }` or `failed { error }`, the first one standing (RUN-3) |
| `FailStep` | `execute` | Reports failure of the open step begun by this execution. Answers `retry { due_at }` or the recorded outcome, `failed { error }` or `completed { output }` |
| `CompleteRun` | `execute` | Completes the run with its output, `ironflowx.run.completed` in the same record (RUN-2, D103). `steps`, the positions this execution reached, is checked before the open step (D110): above the steps begun is `Invalid`; below them fails the run (below); equal with the last open is `Invalid`, `step <n> is open` |
| `FailRun` | `execute` | Reports a body failure, or ends the run with a step's recorded error (`failed_step`). Answers `retry { due_at }` or `ended { run }` |
| `Heartbeat` | `execute` | Names 1–100 different leases, else `Invalid`, and answers one result per lease, in their order: `renewed { lease_until }`, now plus the lease's length, for each the fence takes whose run is `running`, or that lease's own refusal. One record renews every accepted lease; when all are refused nothing is appended |
| `ReleaseRun` | `execute` | Makes the claimed run `queued`, due now, and counts nothing; answers `due_at`. Sent again it answers the same due time and appends nothing, until the run is claimed again or ends: then it is `Conflict` |

An omitted executor code is absent in recorded and returned `RunError` values. A failed run's event has an error object with `message` and, when present, `code`. Its top-level `code` is the run's own code label, as `GetRun` reads it, whatever its function's is by then. The read store uses the message to identify a recorded error. A code without a message is a store failure.

**Creating runs** (RUN-6, D100, D101, D104). An emit, or a batch, creates its runs in its own decision: after event rules decide it, the writer runs `trigger` over the events it stores, and the runs go in the same record as the events. Each new event, in input order, creates one run of each function its name triggers at that moment, in function-name order: `queued`, due at once, with the function's code label then, the next run sequence, the event's ID (D101) and no input, created at the record's time and by its attribution, an emit's key or embedder (TEN-6). A function put after the event gets none of its runs. An idempotent repeat stores no event and creates no run; of a batch, a refused item or a duplicate creates none. `trigger` sees only an emit's new events: the engine's own (`ironflowx.run.completed`, and `ironflowx.run.failed`) are sequenced in an execution decision, which never runs it, so none creates a run even if a trigger on its name were stored, which no put allows (D104). The caps of [Functions](#functions) hold at every put, so, on a store within the caps, an emit meets at most 20 functions per name and is never refused for its triggers (RUN-12), unless run sequences are used up, which refuses it as it refuses a start: execution rules count them in a `u64`, but the read store holds one as SQLite's signed 64-bit integer, so the run after sequence 2^63 − 1 commits and its fold fails the ledger, out of reach in practice; a full batch of 100 events at 20 functions each is one record of 2,000 runs and their deadlines, under the append cap. An emit's answer is unchanged. A committed run wakes a waiting claim as any commit does. A claim of a run an event created carries the event whole, read from the read store: an event a run names that the store lacks is the store's failure, which fails the ledger.

<a id="starting-a-run"></a>

**Starting a run** (D102). A start checks every rule, then that the function exists, then the key. The rules: the input, absent `null`, is one JSON value of at most 524,288 bytes under event data's rules (`check_value`, `Invalid`, `run input exceeds 524288 bytes` or `run input is invalid: ...`); the key, when sent, is 1–256 bytes with no NUL, as an event's (`Invalid`, `a start's idempotency key must be 1 to 256 bytes with no NUL`, through event rules' `check_key`, which an event's key meets too). Then an unknown function, or a name that is no function's, is `NotFound`, `function not found`. Then the key: start keys are a space of their own, beside the events' keys, so an event's key never names a run, and they last as long as the run, which is for ever until runs can be deleted (0.16). Forks share this space ([Forking a run](#forking-a-run)). A key that started or forked a run of the same function answers that run, `duplicate: true`, whatever the input, and appends nothing; one that started or forked a run of another function is `Conflict`, reason `idempotency_key_other_function`, `this key made a run of another function`, hint `use another key`, and appends nothing. A new run stores its input, byte for byte, and writes no event; with a key, the record holds the run, then the key (`Entry::StartKey`, kind 19). A start with a key is safe to send again after a lost answer: the engine's hint says so (`reopen the engine, then start again with the same idempotency key: it answers the run that landed, if one did`), and the client's (`retry with the same idempotency key: it answers the run that landed, if one did`); without one, a retry starts a second run, and the hint says to check first. A key whose run the read store lacks is the store's failure, which fails the ledger, never a second run.

**Waiting** (D90, D96, D113). The wait is measured by a monotonic clock. Admitted, and then `Unavailable` if the engine drains, the engine reads, at the event clock, when a run the claim may take is due (`Ledger::claimable`, which checks the request as `decide` does, so a claim outside the rules is `Invalid` at once), and submits only if one is due now, so an idle claim appends nothing and takes no place at the writer. When none is, it waits for the first of: a commit, the earliest time one of its runs becomes due (a lapsed lease is due when it may be taken, at the later of its deadline and the open's time plus its length), 5 seconds, the end of the wait, a ledger fault, a drain; then it reads again. It takes `Ledger::changes` before each read, which wakes it once a commit is folded, so a fold after the read's snapshot still wakes it (RUN-16). The read waits for no fold, so no fold that does not come holds up the end of the wait or a drain. Behind the last record event time stands still until the clock passes it, so the time to a due run is measured by the clock, and a claim does not spin. The 5 seconds bound how late it sees a clock that was set. When several happen at once: a claimable run first, then a fault or a drain, which end it as `Unavailable`, then the end of the wait, where it is empty. Past the initial drain check, a claim ends empty, or `Unavailable`, when the pre-read sample showed the wait had ended or the drain had begun, or when the read sees a fault. If the sample missed the wait's end or the drain, it reads again and considers any run claimable by then, whether folded or due by the clock. A run on a ledger that failed cannot be read or taken, so a run and a fault together are `Unavailable`. A key revoked during the wait, then a run made claimable, then a drain: the read after the drain finds the run, admission refuses the key, and the claim is `Unauthenticated`, the run still queued. Known and accepted: a waiting claim may take a run that became claimable after the drain began, and its answer then travels during the stop; the order above was kept over a drain that wins at once. It admits the key again before every submission, and that admission is the boundary, as for an emit (D43): a key revoked or expired before it takes no run (the claim is `Unauthenticated`), and one revoked between it and the commit may. Two claims that see one run both submit; one takes it and the other goes back to waiting. Due times need no timer, sweep or background task: they are absolute and read at each claim. The one background task an engine needs is the timer driver, for deadlines ([Run timeouts](#run-timeouts)), which a claim does not wait for; the engine starts none itself, and its host runs the driver (`Engine::drive_timers`, [Seams](#seams)). `Engine::begin_drain`, which the host calls first as it stops, ends claims for good with `Unavailable` (`the engine is stopping`, hint `claim again once the engine is back`); every other operation is served as before. A new claim admitted after the drain began answers `Unavailable` with no read. If the drain starts between the sample and the read, a waiting claim that sees no run reads again. With the drain already sampled, it considers any claimable run and otherwise answers `Unavailable`. A claim returns any run the writer gives it. If the writer gives it no run, it continues the wait checks with the same pre-read sample. At the drain check, a drain already sampled ends the claim as `Unavailable`. A drain first seen after the sample causes another read. A claim at the writer is an in-flight call (D72): it is never raced with the drain, and its answer is never dropped. "At once", on a drain or a fault, means after a read whose pre-read sample sees the drain or a read that sees the fault: a saturated blocking pool, or a fold or a decision holding the read store, stretches that read as it stretches every other operation, and `Engine::close` waits on the same two. A claim that waits needs the runtime's timer.

**Waiting for a run** (D186). A caller that shows a run, or waits for its end, reads `GetRun` with `wait_seconds` and the `seen_journal_length` it last read, rather than polling. A run's journal length is the number of its last journal entry: every entry raises it, and nothing else does, and a fork raises its source's by its one `forked` entry. A lease renewal is no entry: a heartbeat's commit wakes a waiting read, which reads the length it was sent and waits on. The engine reads the run, admits the key again, and answers at once when the length differs from the one sent, higher or lower; otherwise it waits, by a monotonic clock, for the first of a commit, a ledger fault, the end of the wait and a drain, then reads again. It takes `Ledger::changes` before each read, as a claim does, so a commit folded after the read's snapshot wakes it. It sees the drain and the end of the wait before each read, so whichever ends the wait, it answers the run as a read made once that end was seen found it, a commit before the end included: a caller tells a change from the end of the wait by comparing lengths. A drain ends the wait the same way, with the run, not `Unavailable`, and a read that waits sent after the drain began reads once and answers. Nothing else wakes it, no tick among them, so a waiting read reads once at its start, once after each wake by a commit of the environment (commits close together may wake it once) and once at its end, appends nothing and takes no place at the writer. Each read waits for the fold of every write acknowledged before it, as every `GetRun` does, so a fold that does not come holds a waiting read up as it holds a plain one, and a drain ends it once that read returns. The key is admitted again after each read, so a key revoked or expired during the wait gets the admission's refusal, not the run. After a ledger fault its read answers `Unavailable`. `wait_seconds` outside a claim's range is `Invalid`, with a claim's message; one within it, above 0, that names no `seen_journal_length` is `Invalid` with reason `wait_without_seen_journal_length`. Absent or 0, the read answers at once whatever `seen_journal_length` says, absent included. A read that waits needs the runtime's timer. An engine from before D186 ignores both fields and answers at once, with no `journal_length`, which reads as 0: so upgrade the engine before its clients wait. Every run has at least its `created` or `forked` entry, so a length of 0 for a run that exists says the engine cannot wait, and a client that waits again from it would poll.

### Functions

| Rule | Limit |
|---|---|
| Function name, code label | 1–128 bytes of `[A-Za-z0-9._-]` each, else `Invalid`; so `name@code` splits one way |
| Triggers | At most 10 exact event names, each a valid event name the engine does not own (event rules' `check_name`), none repeated, else `Invalid` |
| Functions per event name | At most 20, else `ResourceExhausted`, `an event name triggers at most 20 functions`, with a hint that names the event, quoted and escaped as Rust's `Debug` prints it, how many other functions it triggers, and how many of them to put without it: `"order.placed" triggers 20 other functions already: put 1 of them without it first` (D100) |
| Functions per environment | At most 1,000, else `ResourceExhausted`, `an environment holds at most 1000 functions`, no hint |
| `max_attempts` | 1–100, else `Invalid` |
| `first_delay_seconds` | 1–3,600, else `Invalid` |
| `max_delay_seconds` | 1–86,400, and not below the first delay when both are put, else `Invalid` |
| `run_timeout_seconds` | 1–31,622,400 (366 days), or 0 for none, else `Invalid`, `run_timeout_seconds is 1 to 31622400, or 0 for none`; a put of 0 stores none, so it reads absent |
| `step_timeout_seconds` | 1–86,400, or 0 for none, else `Invalid`, `step_timeout_seconds is 1 to 86400, or 0 for none`; a put of 0 stores none ([Step timeouts](#step-timeouts)) |

A put checks the name, the code label, the triggers and the policy, in that order, each `Invalid`; then whether it is identical to the stored definition, which answers `changed: false` even past a cap; then the environment's cap, for a new function; then the cap of each trigger, in name order. So a new function past both caps is refused by the environment's, with no hint. Triggers are a set, kept and listed in name order. A function counts once against the cap of each name it triggers, however often it is put, and a function already stored does not count against the environment's again; a put with no triggers frees its places. A policy field holds what was put, `None` when not: a default is applied when the policy is used, never stored or checked (D99). There is no delete. The caps hold after every put this rule decides on a store within them, so an emit never meets more triggers than they allow (RUN-12); the writer decides one command at a time, so no put commits between a put's counts and its append. `fold` checks no cap: a format-3 log written by a development build before the caps keeps the functions it holds when it is replayed, and a put that would leave a name over its cap, one of those already over it included, is refused, its hint counting the other functions the event triggers; a put that touches no such name, and that the other rules and the environment's cap take, leaves them as they are. Known limit of such a log: on a store over a name's cap, an emit whose record would pass the 8 MiB append cap is not refused; the append fails, nothing is appended, and the ledger is `Unavailable` until reopened, and the same emit fails it again. With 128-byte names and labels on one 256-byte event name, a full batch (100 events, 4 MiB of data) commits with 117 functions on the name and fails at 118, with or without a 256-byte idempotency key on every event (the record at 117 is 8,356,820 bytes without keys, 8,382,820 with them); with empty data and those keys it commits at 235 and fails at 236, and without keys at 236 and 237; a single small event commits with 150. The remedy, after a reopen, is to put functions without the trigger until the emit fits, as a put's hint counts them. Only a development build of format 3 between #219 and #220 could have written such a log; no released version can (`v0.3.0` writes format 2). An environment already over its cap takes no new function, and a put of an existing function can proceed if it meets the other rules. That leaves the environment above the cap.

**The fence** (RUN-1, D95). Every call that names a lease is checked, in the decision that writes, in this order, and the first failure answers: what the request alone shows (`Invalid`: a position of 0, a step name that is not 1–256 bytes without a control character, an input or output outside its rules, or an invalid failure report), then the lease parses and its run exists (`NotFound`, `run not found`), then its execution number is the run's current one (`Conflict`, hint `this execution was superseded: stop working on this run`; a run never claimed is at execution 0, which no lease names), then the call's key is the one that claimed it (`Conflict`, hint `another key holds this lease`). Once fenced, the rules answer for an execution that is over before applying checks against a running run. One function, `fence`, returns the run the rules then need, in a type whose field is private to the module that holds only the fence, so no rule of an execution call reaches a run without it. A refusal appends nothing. A step the run counts that the read store lacks is the store's failure, which fails the ledger, not a refusal.

A lease's deadline only makes a run claimable (a run's or a step's timeout is a deadline the engine fires, [Run timeouts](#run-timeouts), [Step timeouts](#step-timeouts)). A late call can still use the lease while its execution is running and no later claim has taken the run (D94). A call that appends and keeps the execution running renews its lease to now plus its length in the same record. A begin, recorded step outcome or heartbeat can renew it. A replay appends nothing and leaves the deadline alone.

When an execution is over, its calls fare as below until the next claim supersedes it. Each appends nothing. `Conflict` has the hint `this execution is over`.

| Call | The run has ended, whoever ended it | Released or queued for a retry |
|---|---|---|
| `BeginStep` | `ended { run }` | `Conflict` |
| `CompleteStep`, `FailStep` | The step's recorded outcome, or `Conflict` | The step's recorded outcome, `retry { due_at }` to `FailStep` for the step that was retried, otherwise `Conflict` |
| `CompleteRun` | `ended { run }` | `Conflict` |
| `FailRun` | `ended { run }` | `retry { due_at }` if the body was retried, otherwise `Conflict` |
| `ReleaseRun` | `Conflict` | `due_at` if released, otherwise `Conflict` |
| `Heartbeat` item | `Conflict` | `Conflict` |

An execution a relabel ended fares as a released one, but its `ReleaseRun` is `Conflict` too (D151): it is the fourth way an execution ends, beside a lost lease, a release and a retry, and the run's `relabelled` mark, cleared by the next claim, keeps it. An execution a step timeout ended fares the same way, by the run's `timed_out` mark, with its own message ([Step timeouts](#step-timeouts)).

**Lost leases** (D97). A claim that takes a `running` run counts one lost lease; a step's outcome, an executor's failure report, a step timeout's fire or a relabel sets the count back to 0. A release counts nothing, and a lost lease spends no attempt. The tenth in a row fails the run with `ironflowx.executor_lost`, message `the run lost 10 leases in a row without progress`, and `ironflowx.run.failed` in the same record (RUN-2); its count reads 10 and its execution number is unchanged, so its last execution's calls meet an ended run. A lost lease counted across an open keeps its count: the open writes none, and the next loss after its protection counts on from there.

**Opening** (RUN-18, D96). While the engine is down no executor can renew, so a lease counts its whole length again from the open. The ledger notes the event time when it opens, the later of its clock and the last record (D7), in memory, and a claim takes a `running` run only once its lease's deadline, and that open time plus the lease's length (`lease_seconds` in the read store), have both been reached. The writer passes `decide` the open time beside `now`, and a waiting claim's read takes it from the ledger too; only the claim rule, a relabel's `if_unheld`, an explanation and, from 0.6, a step timeout's effective deadline (fire and `next_deadline`, D175), which use it, read it, so after an open a step timeout also waits out its lease's whole length, whether or not anyone claims the run. The open writes nothing: the deadline a run shows, the fold, the fence and the lost-lease count are unchanged, and a rebuilt `read.db` answers the same (RUN-11). So after an open a run whose executor died waits up to one lease length of event time, and an engine that keeps restarting sooner than that keeps it waiting; its executor's calls are accepted meanwhile and renew the lease, and a release makes the run due at once. The open's time is not a record's: a second open starts the protection again from its own time. A clock set back delays reclaim and future retries until it passes the last committed time, since event time never goes back (D7). A clock set ahead lapses leases early, and the fence still holds.

**Steps** (D89, D91, D92, D93, D110). With `n` steps begun in the run's life, `BeginStep` at position `p`:

| Case | Answer | Appends |
|---|---|---|
| `1 ≤ p ≤ n`, another name is recorded at `p` | `ended { run }`: the run fails with `ironflowx.step_order`, `step <p> is "<recorded>", not "<sent>"`, naming step `p` and its recorded name (RUN-4) | The failure and `ironflowx.run.failed` |
| `1 ≤ p ≤ n`, an outcome is recorded at `p` | That outcome: `completed { output }` byte for byte, or `failed { error }` (RUN-3) | Nothing |
| `p = n`, open, begun by this execution | `run { attempt }`, with the `timeout_at` its begin set | Nothing |
| `p = n`, open, begun by an earlier execution, a sleep | `completed { output: null }` ([Sleep](#sleep)) | The completion and a renewal |
| `p = n`, open, begun by an earlier execution, not `once`, not a sleep | `run { attempt }` | The begin again, for this execution, its `StepDeadline` when a timeout applies, and a renewal |
| `p = n`, open, begun by an earlier execution, `once`, not a sleep | `failed { error }`: the step fails with `ironflowx.unknown_outcome`, `step <p> "<name>" is once, and an earlier execution began it with no outcome recorded`, its recorded outcome and the run's last error; the execution goes on (RUN-5) | The failure and a renewal |
| `p = n + 1 ≤ 1,000`, and `n = 0` or step `n` has an outcome | `run { attempt }`; for a sleep, `sleeping { due_at }`, or `completed { output: null }` when its time has passed ([Sleep](#sleep)) | The begin (D92), its `StepDeadline` when a timeout applies, and a renewal; for a sleep ahead, the begin and its companion, and no renewal; for one passed, the begin, its completion and a renewal |
| `p = n + 1`, step `n` open | `Invalid`: one step at a time | Nothing |
| `p = n + 1 = 1,001`, step 1,000 has an outcome | `ended { run }`: the run fails with `ironflowx.too_many_steps`, `a run has at most 1000 steps`, naming no step | The failure and `ironflowx.run.failed` |
| `p = 0`, or `p > n + 1` | `Invalid` | Nothing |

The name is compared before the outcome is read, so no step answers with another's. A step's name, `once` and input are those of its first begin: a later begin's are checked as any request's are, before the fence, and then only its name is compared; its `once` and input are not kept. `run { attempt }` is one plus the number of failures recorded for that step, reported ones and retried timeouts alike, and carries `timeout_at` when a timeout applies ([Step timeouts](#step-timeouts)). `CompleteRun` with `steps < n` means the code finished without asking for a step an earlier execution began, recorded or open: the run fails with `ironflowx.step_order`, `the code completed after <steps> steps, but step <steps + 1> "<name>" was begun`, naming that step, and answers `ended { run }`. A call that fails the run answers `ended`, not an error (D108), and its record holds `RunFailed` and the run's end event (RUN-2). `ended { run }` carries the run's ID, status and error.

A step's outcome is recorded once: `fold` refuses a `StepCompleted` or a `StepFailed` for a step that has one, and a begin of it again, and the store's error fails the ledger (RUN-3). The same guard protects a completion, an executor's final failure and the engine's `ironflowx.unknown_outcome`.

**Errors.** A run's error has a message, an optional code and an optional step (position and name): a step's failure names that step, a step-order mismatch the step recorded at the position; `ironflowx.too_many_steps` and `ironflowx.executor_lost` name none. A final step error is its recorded outcome. Every reported failure also becomes the run's last error until another is recorded.

**Values.** A step's input is JSON of at most 65,536 bytes (`limits::MAX_STEP_INPUT_BYTES`), a step's or a run's output at most 524,288 (`limits::MAX_DATA_BYTES`); each meets event data's JSON rules through event rules' `check_value`, with its own name in the message (`step output exceeds 524288 bytes`, `run output is invalid: …`). An absent output stores `null`.

### Failure and retries

An executor may report a failure of a step or of the body. An error code, when present, is 1–128 bytes (`limits::MAX_ERROR_CODE_BYTES`) and cannot start with `ironflowx.` (D111). A message is 1–8,192 bytes (`limits::MAX_ERROR_MESSAGE_BYTES`). Neither accepts NUL. `retry_after_seconds` is 0–86,400. These checks run before the fence.

A report spends one attempt of its step or body (D98). A report is retried when it leaves attempts, is not final and is not for a `once` step (D93). The function's current policy applies, including to runs in flight. Defaults are 10 attempts, a first delay of 1 second and a longest delay of 300 seconds or the first delay if longer. The first delay doubles per failure up to the longest delay. The writer supplies a draw through `Draws` for a change of up to 10 percent in either direction, then `retry_after_seconds` can raise the delay beyond the policy cap (D114). The absolute due time is the record's event time plus the delay. A retry ends the execution, queues the run with that due time, and keeps an open step open. A final step failure records the outcome and keeps the execution running.

`FailRun` accepts either `failed_step` alone or `message` with optional `code`, `final` and `retry_after_seconds`. Even an explicit `final: false` conflicts with `failed_step`. A `failed_step` sent alone must be at least 1 (`Invalid`, `a step position is from 1`, before the fence). A positive position is looked up only after the fence and the execution-over answers. On a running execution the named step must have a recorded failure. The run ends with that exact error, including the engine's code or an absent code, without counting a body failure (D116). A body report is accepted with a step open, which stays open.

| Call | Run becomes | Also in the record |
|---|---|---|
| `CompleteRun` | `completed`, with its output | `ironflowx.run.completed` |
| `FailRun` naming a failed step | `failed`, with the recorded step error | `ironflowx.run.failed` |
| `FailRun`, final or out of attempts | `failed`, with the report | `ironflowx.run.failed` |
| `FailRun` or `FailStep` scheduled for retry | `queued`, due after the delay | |
| `ReleaseRun` | `queued`, due now | |
| `BeginStep` of a new sleep whose due time is ahead | `queued`, due at the sleep's due time ([Sleep](#sleep)); a `sleep_until` that has passed completes the step, and the run stays `running` | |
| `RelabelRun` of a `running` run | `queued`, due now, on the new label | |
| A step-order mismatch, too many steps or the tenth lost lease | `failed`, with the engine's error | `ironflowx.run.failed` |

The log keeps every failure's code if present and its message. The record supplies the time, and the preceding claim of that run supplies its execution. `RetryScheduled` stores the absolute due time and error. A terminal report resets consecutive lost leases in `TerminalFailureReported` beside the `RunFailed` holding its error. It counts a body failure only when the executor reports one. The read store keeps each step's failure count, the body failure count, the last error and the queued retry's target. The retry updates each search a primary-key index and touch at most one run and one step. A claim clears the retry target.

**Entries.** Each command that changes something appends one record of execution entries (D112), which carry every value `decide` computed; `fold` derives table values from the stored entry and record using fixed rules (D137). It passes whether a step failure counts and what a retry targets to the tables. Retry policy is read when deciding the command, so a rebuilt `read.db` answers the same (RUN-11). No run entry but `RunCreated`, `RunForked` and `RunRelabelled` carries a code label (RUN-7); `FunctionPut` carries the function's. A claim's record holds, for each run it takes while running or fails, `LeaseLost` before its `Claimed` or `RunFailed`; a step left open and begun again is a second `StepBegan` with its first begin's name, `once` and input and the new execution, which `fold` applies to the execution alone, refusing it for a step with an outcome, under another name or missing; a `once` step's unknown outcome is `StepFailed`; a renewal is a `LeaseRenewed` beside the begin or output that renews, or one per accepted lease of a heartbeat; a release is `Released`. `RunFailed`'s fields are private, as `RunCompleted`'s: only `decide` makes one, with its end event (RUN-2). A record's entries read back as `Stored`, which `fold` applies and from which no `Entry` comes out, so a decoded `RunCompleted` or `RunFailed` joins no decision. A run's attribution is its record's: its creator, its claimant, and its end event's emitter come from the verified grant (TEN-6), but for a run timeout's end event, which a fire writes as `embedder:engine` with no caller (D165, D171).

**Execution model** (D123). The cell test submits generated commands and histories that reach
each Steps and fence row to the real ledger. The model remembers claims, deadlines, attempts and
outcomes, and predicts which run is due next. It checks committed record boundaries, including
the events and their runs, and compares `GetRun` and paged `ListRuns` results before and after
rebuilding `read.db`. An operations test exercises the fence with admitted execution keys. From
0.5 its commands include `Fork` and `Relabel` on runs in every state, and after each command,
accepted or refused, it checks every run: its journal replayed against `GetRun`, two
explanations at one time, and the `next`s it predicts, each decided without committing; it sends
them through the ledger where no scripted step depends on the run staying put, and compares journals entry for entry after the
rebuild (D162). From 0.6 its commands include sleeps, run and step timeouts, clock steps, fires
with a random limit and reopens, all meeting in one case, `timers`, and after each command it
checks TMR-1 to TMR-6 on every run and each run's last step, its deadline included (D181).

<a id="sleep"></a>

### Sleep

A sleep is a step (D166). The executor sends `BeginStep` with its position, its name and `sleep_seconds` or `sleep_until`, and no input. A sleep's due time is a due time like a retry's: a claim checks it, nothing fires for it, and a sleeping run holds no lease (TMR-5).

| The step | Answer | Writes |
|---|---|---|
| New, and its due time is ahead | `sleeping { due_at }`: stop, and claim again | `StepBegan`, then its companion `SleepScheduled` (kind 26) in the same record. The run is `queued`, due at `due_at`, with no lease. The execution is over and nothing is counted, as with a release |
| New, and `sleep_until` is the begin's time or before it | `completed`, output `null`; the execution goes on | `StepBegan`, `StepCompleted` and a renewal. No `SleepScheduled`: the step holds no `sleep_until` |
| Begun as a sleep, by an execution that claimed it once due | `completed`, output `null`, whatever the request's valid sleep field | `StepCompleted` and a renewal of that execution's lease, the first time only |
| Completed | `completed`, output `null` | Nothing, as for any recorded step |

`due_at` is the begin record's event-clock time plus `sleep_seconds`, or `sleep_until` itself. A sleep is checked like any step: a name that differs fails the run with `ironflowx.step_order`. Its due time is set at its first begin, so a later begin of a sleep step answers by what was recorded, not by the request. The execution a sleep ended fares as a released one until the next claim, while the run stays queued: its next `BeginStep` is `Conflict`, with the hint `this execution is over`, and its `ReleaseRun` answers the sleep's `due_at` and appends nothing. A run timeout that ends the run first leaves it an ended run's answers: `ended` to its `BeginStep`, and `Conflict` to its `ReleaseRun` (TMR-032 times out a sleeping run; `every_call_after_each_kind_of_timeout` checks those answers after a run timeout). A relabel keeps the due time, and a fork carries a completed sleep like any step.

An engine before 0.6 ignores the sleep fields and answers `run`. An executor that sent a sleep and is answered `run` must not treat the wait as done: it fails that step for good, with the code `sleep_unsupported` in the reference executors, so the run stops visibly instead of skipping its wait (T14). The reference executors are `ironflowx/ironflow`'s; both do so ([ironflowx/ironflow#64](https://github.com/ironflowx/ironflow/issues/64)).

These checks run before the fence, after the step's position and name, and refuse with nothing appended (D172):

| Check | Else |
|---|---|
| At most one of `sleep_seconds` and `sleep_until`. `sleep_seconds` is 1–31,622,400 (366 days), and `sleep_until` at most 31,622,400 seconds after the begin's event time | `Invalid`, reason `sleep_out_of_range` |
| No `once`, no `input`, no `timeout_seconds` sent, 0 or out of range included: checked before its range | `Invalid`, reason `sleep_with_step_fields` |

A decoded request holds at most one of the two: a binary message that sends both reads as the last one sent, and a JSON body that sets both to values other than `null` does not decode. So only an embedder can send both; the proto client refuses a request that holds both as the engine does, with `sleep_out_of_range`. A time the wire cannot hold, finer than a millisecond or outside years 0001 to 9999, is `Invalid`, as for a key's expiry. A later begin of a sleep step is checked as any begin is, so a refused sleep field is refused there too, before the recorded sleep answers.

### Run timeouts

A function's `run_timeout_seconds` gives each run made of it a deadline: its creation record's event-clock time plus the timeout (D170). A put stores only the duration; a start or a trigger fixes the deadline once, when it creates the run, so a later put of the function does not move a live run's deadline, and a relabel keeps the run's. A fork is a new run: it gets a fresh deadline, the fork record's event-clock time plus the function's run timeout then, or none when the function has none, whatever its source's was (D177). `GetRun` shows `deadline`, the journal's `created` entry carries it, and a fork's `forked` entry, on the fork's side; `Ledger::next_deadline` answers the earliest deadline of a run that has not ended, or the earliest effective deadline of a step that counts ([Step timeouts](#step-timeouts)), whichever is first, leaving out a run whose journal has no room for its fire ([The journal](#the-journal), D188), with the event time it read at. A deadline is a column of the run in `read.db`, folded only from its `RunDeadline`, so it survives a reopen and a store rebuilt from the log. A run keeps counting toward its deadline while it sleeps, and a fire fails a sleeping run as it fails any queued one.

A deadline ends a run whether or not anyone asks. Nothing checks it at a call: `Engine::fire_due(limit)` commits it (D171), as it does a step's ([Step timeouts](#step-timeouts)).

| Fire | |
|---|---|
| Call | `fire_due(limit)`, `limit` a `FireLimit` (1–500): `FireLimit::new` answers `None` for 0 or over 500 and its field is private, so no other limit can be built (D173). Not an operation: no door, scope or CLI command reaches it, and it reads the engine's clock. A test or an embedder that drives time calls it; the timer driver, `drive_timers`, calls it on time (D179) |
| Refused | A drain (`FireError::Draining`) or a ledger fault (`Unavailable`), before it looks for anything due; an append whose outcome is unknown is `Unknown` |
| Submission | One, `Command::Fire { limit }`, attributed to `SubmitAs::engine()` (`embedder:engine`). `decide` takes the batch `due` answers, from the run deadlines (`ExecutionView::deadlines`) and the step deadlines that count (`step_deadlines`) merged, with the writer's own time and the open time, so a call the ledger accepted first counts (T7); a batch may hold step timeouts alone |
| Due | A queued or running run whose deadline is at or before the writer's time (`deadline <= now`); a step whose effective deadline is (D175). A run with both due fails by its run timeout alone: the view lists no step of a run whose own deadline has passed |
| Order and batch | Earliest deadline first, a step's effective one, then run ID as text; at most `limit` runs in one record, with a `RunFailed` and an end event for each run timed out, a `RetryScheduled` for each step retried, and a `StepFailed` and a `Released` for each step that fails for good. A full batch stays far under the append cap (RUN-12) |
| Each run | `RunFailed` with `ironflowx.run_timed_out` alone and the message `the run passed its deadline, <ms> ms after the epoch`, as the engine's other failures write it: no body failure is counted, leases lost in a row are kept, and its due time and retry target are cleared. Its end event is `ironflowx.run.failed`. A queued run and one an execution holds fail alike; that execution's calls then fare as for any ended run |
| Each step | While attempts remain under the policy and the step is not `once`: `RetryScheduled` with `ironflowx.step_timed_out`, the message `step <p> "<name>" passed its deadline, <ms> ms after the epoch` and the step, as a retried `FailStep` writes it, due after the policy's delay: one attempt counted. On the last attempt, or for a `once` step: `StepFailed` with that error, the step's outcome, one attempt counted, then `Released`, so the run is due now and its code sees the failure on its next begin (D178). Either way the run is `queued`, its `timed_out` mark set (D176), and no end event is emitted |
| Full journal | A run whose journal has no room for its timeout's entries, 1 for a run's and 2 for a step's, is not due, so a fire is never refused for room ([The journal](#the-journal), D188) |
| Nothing due | The decision holds nothing: nothing is appended, no event is emitted, and `fired` is 0 |
| Answer | `Fired { fired, next_due }`: the runs failed by their run timeout, and the steps whose attempt was retried or failed for good, and the earliest deadline still pending after the batch, a step's effective one included, or none. Room is judged before the batch is applied, so it may name a deadline of a run whose last journal numbers this fire took, which no fire will take (D188). After a full batch `next_due` may be in the past, and the next fire takes the next batch; after one that is not full nothing due is left, and `next_due` is none or ahead (TMR-2). So after a long outage, overdue run timeouts drain at 500 a record, one fire after another |

**The timer driver** (D179). `Engine::drive_timers()` fires each deadline once it has passed, with no request, while its run's journal has room for the fire: one free journal number for a run timeout, two for any step timeout, one that would be retried included ([The journal](#the-journal), D188). It reads `Ledger::next_deadline`, then waits for the first of that deadline by the engine's clock, a commit (it takes `Ledger::changes` before each read or fire, so a commit that sets an earlier deadline wakes it), 5 seconds, a drain or a ledger fault; then it reads again. It calls `fire_due` with the most a fire takes, 500, only when the deadline read has passed at the event time the read chose it by, the later of the engine's clock and the last folded record's time (D7), which `next_deadline` answers with it: grounds to submit a fire, though the writer decides at its own time what is still due, and a fire that finds nothing appends nothing. So a clock set back behind the last record, or back between the read and the decision, delays nothing the writer finds due. After a fire it reads again and fires again if a deadline is still passed, as a full batch may leave one; otherwise it waits until the deadline, by the engine's clock. A drain ends its read and its wait at once; a fire a drain refuses ends it too, and a fire submitted is awaited. So with nothing due it submits nothing and appends nothing, and while it runs a timeout whose run's journal has that room fires within about a second of its effective deadline (TMR-7). It returns `Ok` once the engine drains, and the ledger's `Fault` once a read or a fire meets a failed ledger, or a fire's outcome is unknown; the host then closes the engine and opens it again. It borrows the engine, so its host runs it over the engine it shares and ends it before it closes the engine: `ironflowx-host`'s `serve` spawns it beside its accept loop, ends it at the drain and joins it before the close ([Host and CLI](#host-and-cli)). Nothing else starts it: an embedder that never runs it, nor calls `fire_due`, gets no timeouts, and sleeps and retry delays still work, since a claim checks a due time itself. An embedder that wants timeouts runs it on its own task, `tokio::spawn(async move { engine.drive_timers().await })` over an `Arc<Engine>`, calls `begin_drain` and awaits that task before it closes the engine.

Known limits: a timeout fires at or after its effective deadline by the event clock, never before, late by the driver's wake-up and its fire's turn at the single writer, behind the submissions queued before it; a deadline behind full batches of 500 earlier ones waits for each of those fires, one record each, and for what is queued before each; a host clock that jumps forward fires deadlines early, and one that steps back delays a deadline past the last record until it reaches that deadline again: the event clock never goes back, but it bounds nothing in wall time. A million runs sharing one deadline drain at 500 a record, one record after another, until admission control and budgets (0.11 and 0.17). A timeout fences the execution but cannot stop its process: an executor that ignores `timeout_at` and `Conflict` keeps working, and nothing it reports counts, by design, since the engine reaches an executor only through the protocol.

A run's deadline is a fact of every explanation, not a reason (a `leased` one also names its open step's, [Step timeouts](#step-timeouts)): a run past its deadline that has not fired yet is explained where a claim would find it, so explain and a claim still agree, and a claim may take it; the fire whose batch takes it (TMR-2) fails it and fences that execution, whose calls then fare as for any ended run (D177). If its journal is full, every fire leaves it out, and a claim that meets it is refused ([The journal](#the-journal), D188). A timed-out run is explained as `failed` with `ironflowx.run_timed_out`, and its one `next`, while its journal has room for the fork's entry (D188), is a `ForkRun` from the step left open, or else one past the last recorded step, as for any error that names no step (D161).

### Step timeouts

A function's `step_timeout_seconds` is a default, and a begin may send `timeout_seconds`; both are 1–86,400, absent or 0 for none, and the lower one applies (D174). A begin that has one writes `StepDeadline` (kind 25), the begin record's event time plus the timeout, as the companion of its `StepBegan`. The executor reads it as `run { timeout_at }`, `GetRun` as `step_deadline`, the journal's `step_began` as `deadline`, and a `leased` explanation as `step_deadline`. A later execution's begin of a step left open reads the function's current default and sets its own deadline; a replayed begin keeps the one it set. A sleep takes no `timeout_seconds`, not even 0 (`sleep_with_step_fields`).

The deadline belongs to the execution that began the step, and stops counting when that execution ends in any way: a step's outcome, a release, a retry, a lost lease, a relabel or the run's end. Its effective deadline is the later of the deadline and the open's time plus the execution's lease length, the claim's own rule (D96, D158), so a slow restart does not time out an executor that is still working (D175). Fire fails the attempt then, by `embedder:engine`: while attempts remain, writing what a retried `FailStep` writes; on the last attempt or for a `once` step, recording the failure as the step's outcome and releasing the run, due now, so the code sees it on its next begin and decides, as it does for any final step failure (D178). A timeout is a lower bound: a call the ledger accepts before the fire commits counts, and the fire finds nothing due (T7).

Fire sets the run's `timed_out` mark, and the next claim clears it (D176). Until then, while the run stays queued, the timed-out execution fares as a released one, except where a released one would read its own report as taken:

| Call from the timed-out execution | Answer |
|---|---|
| `BeginStep`, `CompleteRun`, `Heartbeat` item | `Conflict`, `this execution timed out`, hint `this execution timed out: stop working on this run` |
| `CompleteStep`, `FailStep` | A step recorded earlier answers its outcome. The step that timed out answers its recorded failure if the timeout was final, and otherwise `Conflict`, as above, never `retry` |
| `FailRun`, `ReleaseRun` | `Conflict`, as above, never `retry` or `due_at` |

A run that ends meanwhile, by its run timeout, answers that execution as any ended run does.

After the next claim the timed-out execution is superseded, and every call of it answers `Conflict`, `the lease is not the run's current execution`. The next execution's begin of a step a final timeout failed answers `failed` with that error and writes nothing.

Explain shows a retried timeout as `retry_delay` with its error, code `ironflowx.step_timed_out`, and a final one as `waiting_for_claim`, queued because `released`, the step's failure on record.

The ledger indexes open steps by their stored deadline, and fire and `next_deadline` order them by the effective one; after a reopen the two orders differ where lease lengths differ. An effective deadline is never before the stored one, so the step query reads the index in stored order, keeping the earliest by effective deadline, and stops at the first step whose stored deadline, then run ID, sorts after the last one kept: one step past the limit, unless the open's protection reorders them, and then only the steps whose deadline falls before the open's time plus the longest lease (D178). An open step keeps its deadline only while the execution that began it holds the run: a release, a retry, a relabel that ends the execution, a claim that takes the run again and the run's end each clear it, so the index holds no step of a queued, taken-over or ended run. A store a #361 build wrote kept such deadlines, and a `once` step's whose later begin recorded an unknown outcome: it lacks `function_triggers`, so open rebuilds it (D182), where #362's open replaced its index in place, first clearing them (D178). The read is bounded by the limit and the one step it looks ahead, plus two kinds of step it reads and cannot skip: the open timed steps the open's protection can reorder (a stored deadline before the open's time plus the longest lease), and those of running runs past their own run deadline. Both are capped by the executions in flight and drain at 500 a record, the first as fires take them once the protection passes, the second as fire ends those runs. Measured on SQLite, a read of one step costs 52 VM steps with 100 or 10,000 timed steps outside the protection, 2,014 and 200,014 with them all inside it, and 1,114 and 110,014 with that many runs past their run deadline.

### Forking a run

An operator can fork a queued, running, completed or failed run. For example, `ironflowx runs fork --run-id <source> --from-step 2 --code v2` carries the outcome of step 1 and lets an executor perform step 2 on `v2`. Omitting `code` uses the function's current label. A fork from step 1 starts the function again. A fork of a live run leaves both runs able to complete independently.

The engine checks the `write` grant, then checks that `from_step` is in 1–1,001 and validates any code label under the function label rules. A step number outside that range is `Invalid` with reason `from_step_out_of_range`. An unknown or malformed source ID is `NotFound`. If a preceding step has no recorded outcome, `Invalid` carries reason `steps_not_recorded` and a hint naming the highest allowed step. After the key ([Keys](#fork-keys)), the source's journal must have room for its `forked` entry: up to the last journal number once the source has ended, and outside the engine's reserve while it has not ([The journal](#the-journal), D188); else `Invalid`, `journal numbers are used up`, with nothing appended. A keyed repeat answers its run first, since it appends nothing.

<a id="fork-keys"></a>

**Keys** (D102, D160). A fork's `idempotency_key` is a start key: 1–256 bytes with no NUL (`Invalid`, reason `invalid_idempotency_key`, `a fork's idempotency key must be 1 to 256 bytes with no NUL`), checked with `from_step` and `code`. The key is looked up after the source and its recorded steps, and before only the source's room for its entry, so a repeat whose `from_step` breaks the range, or needs a step before it that the source has not recorded, is refused as such, not answered. A key that started or forked a run of the source's function answers that run, `duplicate: true`, whatever `from_step` and `code`, appends nothing and leaves no `forked` entry on the source; the run need not be a fork of this source, since a key names a run of a function, not a source. A key that started or forked a run of another function is `Conflict`, reason `idempotency_key_other_function`, with `StartRun`'s message and hint. A new keyed fork's record holds its `RunForked`, its `RunDeadline` (kind 24) when its function has a run timeout, then `Entry::StartKey` (kind 19), as a start's does, so a start of the same function with that key answers the fork's run. A keyed fork is safe to send again after a lost answer, when both attempts reach an engine that takes fork keys. The engine's hint says so, and says what a reopen on an older build does (`reopen the engine, then fork again with the same idempotency key: an engine that takes fork keys answers the run that landed, if one did; one reopened on a build before fork keys ignores the key, so check first what landed`); the client passes it through as sent. An engine built with `ForkRun` but before fork keys ignores wire field 4, as proto3 does an unknown field, so a keyed fork reaches it as an unkeyed one, and its retry forks again. The same holds across an upgrade: a first attempt an older engine committed holds no `StartKey`, so a retry on a newer one forks again. The client cannot tell which engine answered either attempt, so its hint names both (`retry with the same idempotency key only if both attempts reach an engine that takes fork keys: it then answers the run that landed, if one did; else check first what landed`). `ForkRun` and its keys ship in one release, 0.5, so no released engine is that older one. An engine rolled back past this change still reads the log while it holds no entry that build does not decode (a timed fork's `RunDeadline` after its `RunForked` answers `Corrupt` there, D177): kind 19 folds as before, so a keyed fork's key names its run for a start, but a fork's key is then ignored. Without a key, both hints say to check first: a retry forks again. The writer's one-at-a-time decisions (D15) put the key's lookup and its append in one decision, so no other start or fork can take the key in between.

The fork is queued and due at its creation time, with its creator taken from the grant. It keeps the source's input or event ID. Its execution, body failures and lost leases start at zero, and the first new step attempt is 1. Its deadline is fresh, from the function's run timeout when the fork is made ([Run timeouts](#run-timeouts), D177). `GetRun.forked_from` gives the immediate source's `run_id` and `step`. Each carried step counts toward the fork's step count. A name mismatch fails the fork with `ironflowx.step_order`. A carried final failure or completed output replays like an ordinary recorded step, including a completed `once` step. Forking *at* an unknown `once` step lets the new run begin it again.

The decision resolves consecutive positions to ranges that name their original recording runs. Log kind 21, `RunForked`, holds those ranges, the new run ID and sequence, function, code, source ID and fork step. Each range needs 20 bytes, including its binary run ID. The record stays below 24 KiB at the limit of 1,000 ranges, with a keyed fork's 256-byte `StartKey` too. The fold inserts one reference per carried step into `carried_step_origins`. Reads follow that reference directly to the recorded outcome, even after several forks. The corresponding journal row stores its related run in `journal_related`, keyed by run and entry number. Before replay or a descendant fork, both references must agree and the referenced step must have exactly one recorded output or error. A missing outcome fails the read, including for a `once` step. The fork kept the journal's column layout; the relabel adds columns to it, and an older writer rebuilds rather than reuse it (D153).

The source gains one `forked` journal entry naming its target, so its journal length grows by one. Its run row, lease and steps stay as they were. The new run's journal begins with `forked` naming the source, followed by one `carried` per preceding step, all stamped with the fork's time and grant. A fork emits its own end event when it completes or fails.

<a id="relabel"></a>

### Relabel

`RelabelRun` changes the code label of a run that has not ended (D150). The run keeps its ID, so the key a step derives from the run ID and its position stays the same. A run on a label no executor serves stays `queued`, or `running` once its lease lapses, until it is relabelled.

| The run is | After |
|---|---|
| `queued` | `queued` with the new label, the same due time and the same retry |
| `running` | `queued` with the new label, due now, with no lease. Its execution is over and nothing is counted: until the next claim its calls fare as a released one's, but `ReleaseRun`, which is `Conflict` too (D151) |
| `completed` or `failed` | Refused: `Conflict`, reason `run_ended`, hint `this run has ended: fork it`, left out when the run's journal is full, as a fork would be refused (D188) |
| `queued` or `running`, and already on that label | Unchanged: nothing is appended, the answer has `changed: false`, and a `running` run goes on running |

Checked in this order, and the first failure answers: `code` keeps a label's rules (`Invalid`); the run exists, and its ID parses (`NotFound`, `run not found`); it has not ended (`Conflict`); it is not on that label already (`changed: false`); with `if_unheld`, no execution holds it (`Conflict`, reason `run_held`, hint `an execution holds this run`); and its journal has room for one more entry outside the engine's reserve ([The journal](#the-journal), D188; `Invalid`, `journal numbers are used up`, with nothing appended, and `ExplainRun` offers no relabel of such a run). A relabel appends one entry, `RunRelabelled`, with the run, both labels and whether it ended an execution, and is made by the verified grant (TEN-6).

A relabel sets the count of lost leases in a row to 0 and leaves every attempt count alone: the new code has lost no lease, but a step that failed five times has failed five times (RUN-9).

From the next claim on, only an executor that names the new pair gets the run (RUN-7). Its recorded steps answer as before; a step the new code names differently fails the run with `ironflowx.step_order` (D110). A step left open is begun again, or, if it is `once`, fails with `ironflowx.unknown_outcome`: relabelling a `running` run gives up the work of its open step, as a lost lease does.

**`if_unheld` makes a relabel safe to send late** (D152, OPR-13). With it, a relabel that would change the label is refused when an execution holds the run (one already on that label answers `changed: false` first): the run is `running` and a claim may not take it, by the claim's own predicate (`lapses_at`: the later of the lease's deadline and the open's time plus its length). It is checked in the decision that writes, so it cannot lose a race with a claim or a renewal. Without it a relabel acts on a run in any state that has not ended, which is how an operator takes a run from an executor on purpose.

A label is not checked against anything: the engine stores no code and does not know which labels exist.

### The journal

A journal is the entries about one run, in commit order (D140). `fold` writes each entry in the same transaction as the change it describes, so no change exists without one.

| `kind` | Written when | Fields |
|---|---|---|
| `created` | An event or a direct start created the run | `function`, `code`, and `event_id` or `input`; `deadline` when its function has a run timeout |
| `forked` | A fork was created from this run | `to.run_id` names the child and `step` is the fork point |
| `forked` | This run was created by a fork | `from.run_id`, `from.step`, `function`, `code`, and either `event_id` or `input`; `deadline` when its function has a run timeout (D177) |
| `carried` | The fork inherited a recorded step before its fork point | `position`, `name`, `once`, the recording run's ID in `origin`, optional `input`, and either `output` or `error` |
| `claimed` | A claim took the run | `execution`, `lease_until`; `lost_lease` and the new `lost_leases` when it took a `running` run |
| `released` | The executor gave the run back, a sleep queued it, or a final step timeout ended the execution, by the engine after its `step_failed` | `execution`, `due_at`: now, or the sleep's due time |
| `step_began` | A step was begun for the first time, or again by a later execution | `execution`, `position`, `name`, `once`, `input`; `sleep_until` for a sleep, and `deadline` for a begin a step timeout applied to, from its companion |
| `step_completed` | A step's output was recorded | `execution`, `position`, `output` |
| `step_failed` | A failure of a step was reported, the engine failed a `once` step whose outcome is unknown, or a step timeout failed an attempt, retried or for good (`ironflowx.step_timed_out`, by the engine) | `execution`, `position`, `error`, `attempt`, `final`, `due_at` when it is retried |
| `body_failed` | A failure outside any step was reported and the run is retried | `execution`, `error`, `attempt`, `due_at` |
| `relabelled` | The run's code label was changed | `from`, `to`, and `execution` when a relabel ended one |
| `completed` | The run ended with its output | `execution`, `output` |
| `failed` | The run ended with an error, an executor's or the engine's | `execution`, `error`, `body_failures` (the run's failures outside any step as it ended, from its row: an error that names no step does not show whether its report counted, since a 0.4 writer stores a step's failure without its step); `lost_leases` when the tenth lost lease ended it |

**A lease renewal is not an entry** (D141), by a heartbeat or by any other accepted call: a step that runs for an hour would add 180 that say nothing. The lease deadline is the one field of a run its journal does not give: a `claimed` entry holds the deadline the claim set, not the latest. `replay(run, entries)`, pure and sharing no code with `fold`'s tables, adds a journal up to the run `GetRun` reads, but for that deadline (OPR-1), its journal length the last entry's number; the `Run` it returns has sequence 0, which no entry holds and `GetRun` does not answer.

Every entry has `at`, the event-clock time of its record, and `by`, who made it, `key:<key-id>` or `embedder:<name>`, from the verified grant (TEN-6), or `embedder:engine` for an entry a fire wrote, which no grant made (D165, D171). Numbers are dense: a run's entries are 1, 2, 3 and so on, and an entry never changes or goes. A started or triggered run has one entry, `created`, until a record next journals it: a claim, a relabel, a fork from it, or the fire of its deadline, which fails a run nobody claimed.

**The engine's reserve** (D188, [#404](https://github.com/ironflowx/foundation/issues/404)). The last journal number is `u32::MAX`, and no call appends past it: a call that would is `Invalid`, `journal numbers are used up`, and appends nothing. A call that names the run it appends to, every call but one that picks its runs itself (a claim, a fire), also leaves the last 13 numbers of a run to the engine while the run is live: it is refused when an entry it appends to a run that has not ended, and that the call does not end, would be numbered past `u32::MAX` − 13. So a run whose code fills its journal still ends through claims and fires alone, which no caller sends for it and which would otherwise be refused, holding it live for good. 13 is the most those take: a step timeout's `step_failed` and `released`, then a claim, a claim after each of 9 lost leases, and the tenth lost lease's `failed` (`max_lost_leases` + 3). A call that ends the run (`CompleteRun`, a final `FailRun`) and a fork of an ended run need no reserve, since nothing the engine does appends to an ended run. A run created by the call starts its journal, so only runs that exist are counted, a fork's source by its `forked` entry. A fire leaves out a run whose journal has no room for it, 1 entry for a run timeout and 2 for a step's, even one that would be retried, which appends 1: fired, it would take the last number and leave a retry no claim could take. `Ledger::next_deadline` leaves that timeout out too, so the timer driver neither fires it nor waits on it, and every other run's timeouts still fire. A claim does not leave a run out: one that meets a run whose journal is full is refused, every time, so once that run is the earliest due it blocks every claim that names its function and code label, whatever else the claim names. The function's work goes on once it is put under a new code label, its other live runs with room for a relabel outside the reserve are relabelled to it, and executors claim the new label and not the old one, where the full run stays. Only a journal written before the reserve can be that full. An ended run whose journal is full is refused a relabel with no hint to fork it.

**Where it is kept.** In `read.db`'s `journal` table, folded from records (D140). One row per entry, by run and number, with its kind, `at`, `by` and the kind's fields. A `step_failed` or `body_failed` row holds its error whole, so the journal keeps every failure, where the run keeps its last error alone, and a step's row only the failure that ended it. A `step_began` or `step_completed` row points at its step's row for the input and output instead of holding them again. `fold` works out every row from the stored entry and its record (D137): a claim's or a failure's `lost_leases` from the `LeaseLost` before it in the same record. The table numbers each row, the next in its run. A read derives each entry's execution from the latest `claimed` row before it, and a failure's attempt from the counting failures before it at that position, or the body failures before it. Open rebuilds a store whose `journal` table does not prepare, so a 0.4 store gains every journal from the log (OPR-2, D142), and one a 0.4 binary has folded records into since, whose journal lacks their entries: `meta.journaled`, which only a fold that keeps the journal advances, then trails the applied position (D143). Entries whose run's row is gone are a store that lost the row: the read fails with the store's error rather than answering `NotFound`.

`GetRunJournal` reads a page of entries, with each step's input and output joined from its row, by these rules (D159):

| Rule | |
|---|---|
| Order | Oldest first. It is a history, and the first page is where a reader starts |
| Page | 20 entries when no `limit` is given, 200 at most, and it stops before its payloads pass 3 MiB, with at least one entry if any is left: the events page's rule, by the same `PageBudget`. An entry's payload is its input (`created`, a fork's `forked`, `step_began`), its output (`step_completed`, `completed`), its error's code and message (`step_failed`, `body_failed`, `failed`), or a `carried` step's input, output and error, in bytes; exactly 3 MiB fits. No entry is over 3 MiB through the engine, since an input or output is at most 512 KiB, but the rule holds one alone on its page. The read store asks about each row by the lengths of its columns before it reads the row or its step, so it never reads the entry that ends a page, and a damaged row past a page does not fail it: a damaged row fails the page that holds it, and a later page that takes an execution or a failure's code from it. Only the last page lacks `next`, also when it is full |
| `position` | Only the entries of that step, on every page: each of its begins, its failures and its completion, or its `carried` entry in a fork (O3). A body failure names no step and is not among them, nor is either `forked` entry, which names the source's step. A position the run never reached is an empty page; 0 is `Invalid` with reason `position_out_of_range` |
| Execution and attempt | Worked out as for a whole journal, whatever the page: the read takes the latest claim before the page, and each failure before it of a step on the page, or of the body, from `journal_before`; a page by position reads the latest claim before each of its step's rows, and shows none |
| Cursor | `<incarnation token>.<run ID>.<last number>`, the run ID as `GetRun` prints it and the number with no sign or leading zero. One that does not decode, names another incarnation, or is another run's, is `Invalid` with no reason, as every list's cursor is. A caller repeats the same `position` with `next` to go on with the same step |
| Checks | The run ID's form, then the cursor, then the position, then whether the run exists |

### Partial output

The engine records a step's output once, from `CompleteStep`, and carries nothing before it (D184). An executor that shows a reader pieces of a step's output as they arrive, such as a language model's reply, sends them itself, beside the engine. The executor's process may hand them to as many of its own readers as it likes, all behind the same `GetRun` check, below.

What a reader may take from a piece:

- It is provisional and never an outcome. The recorded outcome, once the step has one, replaces whatever was shown.
- It may come from an execution that a later claim, a relabel or a fire has since ended. The engine cannot take back a piece a reader has seen.
- A crash loses it. The next execution begins the step again, and its reader starts from nothing.

A reader that needs any guarantee waits for the outcome.

**Checking the fence before forwarding.** Before it forwards a piece, or a batch of pieces, the executor reads `GetRun` and forwards only while the run is `running` and its `execution` is the executor's own. Those are the conditions on which its own calls can still change the run: the execution number the fence checks and the `running` the rules check after it, less the key, which is the executor's. A run whose lease has lapsed but that no claim has taken still passes, as its calls do. A piece sent within one check of the execution's end may still reach the reader. The check is a read: it appends nothing and needs `read`, which an embedder's call holds. Comparing the lease deadline the executor holds with its clock is not a check: a relabel or a fired timeout ends the execution before its deadline. `examples/embed`'s reference loop makes this check as `Attempt::holds`, in [`src/executor.rs`](../examples/embed/src/executor.rs), and its `executor` binary shows a piece withheld after a relabel (D189).

The engine carries no piece to a reader in another process, such as a client of a served engine. Through the engine, such a reader sees the open step's name in `GetRun` and its recorded begin and outcome in `GetRunJournal`, but cannot follow its pieces. No reader needs a fenced, unrecorded channel to such readers yet, so [#393](https://github.com/ironflowx/foundation/issues/393) is not planned; it reopens when a client of a served engine has to follow a step's pieces (D184).

<a id="explain"></a>

### Explain

`ExplainRun` answers which of seven situations a run is in (D154, D168). The reason follows from the run's status and the two times a claim reads, the event time now and the ledger's open time, by the claim's own predicate (`lapses_at`), so an explanation and a claim cannot disagree on when the run is due (D158, OPR-4); a claim that picks it still checks its journal's room ([The journal](#the-journal), D188):

| Status | And | Reason |
|---|---|---|
| `queued` | Its due time is reached | `waiting_for_claim` |
| `queued` | Its due time is ahead, and a sleep set it | `sleeping` |
| `queued` | Its due time is ahead, and a retry set it | `retry_delay` |
| `running` | Its lease has not lapsed: now is before `claimable_at` | `leased` |
| `running` | Its lease has lapsed: now is `claimable_at` or later | `lease_lapsed` |
| `completed` | | `completed` |
| `failed` | | `failed` |

Exactly one row matches any run. The set is open on the wire: `reason` is text, and a client that meets one it does not know reads the facts.

| Reason | Facts | `next` |
|---|---|---|
| `waiting_for_claim` | `since` (its due time); `queued_because`: `created`, `released`, `retried`, `relabelled`, `forked` or `slept`; `code`; `function_code` when the function's label differs; `leased_on_label` | `RelabelRun` to the function's label, with `if_unheld`, when it differs and the run's journal has room for one more entry outside the engine's reserve (a relabel into it is refused, Relabel, above) |
| `retry_delay` | `due_at`; `step`, or none for the body; `attempt` of `max_attempts` (the policy's, else 10); `error`, the failure being retried | None |
| `sleeping` | `due_at`; `step`, the sleep's position and name | None: the run is due at `due_at` |
| `leased` | `execution`, `held_by`, `lease_until`; the open `step`, if any, and its `step_deadline` when its begin set one | None: an execution holds the run |
| `lease_lapsed` | `lease_until`, `claimable_at`, `lost_leases` of `max_lost_leases` (10), `code`, `function_code`, `leased_on_label`; the open `step`, if any | `RelabelRun`, as above |
| `completed` | `ended_at`, `execution` | None |
| `failed` | `ended_at`, `error` with its step, `execution` (D155) | `ForkRun` from the step below (D161), when the run's journal has room for the fork's entry on it (a fork at the last journal number is refused, Forking a run, above) |

`queued_because` names the last thing that left the run queued: the kind of the latest such entry in its journal (`created`, `forked` for a fork's `forked` entry, `released`, or `slept` for a sleep's `released`, `relabelled`, or `retried` for a `body_failed` or a retried `step_failed`). So a run relabelled during a retry delay reads `relabelled` once it is due, and a fork that was released reads `released`. Every reason of a fork carries `forked_from`, the run it was made from and the first step it may perform again, as `GetRun` reads it. Every reason of a run with a deadline carries `deadline`, as `GetRun` reads it, a passed one that has not fired included (D177).

**A failed run is offered its fork** (D161), while its journal has room for the fork's entry (D188). The fork starts at the step the error names; else at the step left open; else one past the last step, which has an outcome. A run that failed with `ironflowx.too_many_steps` starts again at step 1:

| A run that failed with | `ForkRun` from |
|---|---|
| A step's final failure, named by `FailRun` | That step |
| `ironflowx.step_order` at position `p` | `p`. When `CompleteRun` reported fewer steps than the run has, `p` is the first step the code did not ask for (D110) |
| `ironflowx.unknown_outcome`, a `once` step | That step |
| `ironflowx.executor_lost`, with a step open | The open step; with none open, one past the last step |
| A failure of the body | One past the last step with an outcome: 1,001 when all 1,000 have one; the open step, when one is |
| `ironflowx.too_many_steps` | 1 |

Only the last step begun can be open, so every step before the one offered has an outcome, and the fork is not refused `steps_not_recorded`. Its request is `{"run_id":"<id>","from_step":N}`: no `code`, so the fork takes the function's label, and no key. Its effect names the step it starts from, the run's input or event, which the fork keeps, and the outcomes it carries, and, when the step at `from_step` is `once`, says the fork begins it again (O11): the operator, who can look at the world outside, decides to. A fork is offered only to a failed run: a fork of a run that has not ended leaves two runs doing one job.

**A `next` is ready to send** (D157, OPR-5). It names the operation, its whole request as JSON text, the same through every door, the scope it needs and its effect in one sentence. Sent as it stands while the run is as the explanation saw it, it is not refused, unless the environment's run IDs or sequences are used up. A key that can only read still learns what would help. A relabel's next always sets `if_unheld`, so one that would change the label while an execution holds the run is refused, `run_held` (D152), and one to the label a live run is already on answers `changed: false`; once that execution has given the run back, it moves it; a client refuses an explanation whose relabel does not, names another run or label, reads as a read, holds a field twice or more than these, or comes with a reason that offers none, and an explanation of another run than the one asked for, `Unavailable` (D154). It refuses a fork's next, too, that is not of this run, on a failed run, a write, with `run_id` and `from_step` once each and nothing more, from the step the error names, from 1 after `ironflowx.too_many_steps`, and else from a step in 1–1,001; a reason of a later release on a failed run may offer one (D161).

**`leased_on_label` counts leases, not executors** (D156). It is how many runs of the same function and code label are `running` with a lease a claim may not take. An idle executor of the label takes a waiting run within moments, so a run that still waits has at most busy executors, and each holds a run. More than zero: a lease on the label is live. Zero: most likely nobody serves the label. An executor that died counts until its lease lapses.

**An explanation is committed state** (OPR-11). It reads one snapshot of the read store, the event time and the open time, nothing else the engine holds in memory: no waiting claim, no connection. Asked twice with nothing committed between, at one time, it answers the same, and it appends nothing (OPR-3). A reopen starts every lease's length again (RUN-18), so a run that read `lease_lapsed` before a restart reads `leased` after it, as a claim would find.

### Known limits of operating a run

| Limit | Until |
|---|---|
| A fork of a run that has not ended leaves two runs doing one job, and the first cannot be cancelled. Explain offers a fork only for a failed run | 0.8 |
| A journal grows with every claim and release, and nothing trims it | 0.16 |
| Deleting a run whose outcomes a fork reads has no rule yet; a redaction of a shared outcome will reach every run that reads it | 0.16 |
| `leased_on_label` counts leases, not executors: a dead executor's run counts until its lease lapses, so a zero can be up to one lease length late, and an open protects every lease for its whole length again (RUN-18), so a count can go from zero back up after a restart | By design |
| A fork or a relabel acts on one run; many runs take a list (`ListRuns` by `code`, D139) and a loop | Not scheduled |
| An executor of the old label that holds a relabelled run learns it at its first call that would change the run: a repeated `CompleteStep` of a recorded step still answers its outcome (FRK-040) | By design |

## Keys

| Part | Rule |
|---|---|
| Text | `ixk_` + the key ID's 36-character text form + `_` + 43 base64url characters without padding (256 random bits): always 84 characters, parsed by position, since the secret may hold `_` and `-` (D46). Anything else is malformed, including an uppercase or non-v7 key ID and a non-canonical last character |
| Key ID | The key's UUIDv7. Not a secret |
| Stored | The `KeyDigest` of the whole key text, and the environment ID and token current when the key was made. The secret is never stored, logged or returned after creation |
| Valid | Parses; a record exists for the engine's environment ID and token; digests match, compared in constant time; not revoked; not expired: `now < expires_at` when an expiry is set, by the clock the engine was opened with, and `expiry_recorded` unset |
| Scopes | A non-empty set of `read`, `write`, `admin`, `execute`, none implying another (D27, D107). The bootstrap, seed and recovered keys hold all four. A key holding `execute` alone can ask `whoami` and work on runs: claim one, and call `begin_step`, `complete_step`, `fail_step`, `complete_run`, `fail_run`, `heartbeat` and `release_run` on its lease |
| Created | By a key holding `admin`, or by an embedder's call (D121), which holds every scope and never expires. Scopes default to `{read}` when none are asked for, and must be a subset of the creator's. The expiry must be after now and no later than the creator's; no expiry only when the creator has none (D28). A label is 0–128 bytes of UTF-8 with no control character (Unicode Cc). At most 1,000 created keys per environment hold a slot: a key holds one until it is revoked or its expiry is recorded, whatever the clock reads. All checked inside the transaction, with now read after the write lock, the creator's record read again there |
| Origin | `Minted` for a bootstrap key the engine minted; `Seed` for a key the host supplied; `Recovered` for one recovered from the data directory, which is labelled `recovered`; none of these has a creator or holds a slot. `Created` keys name their creator in `created_by` (D35): the creating key, or the embedder whose call created it (D121) |
| Status | `Revoked` when `revoked_at` is set, whatever the expiry; otherwise `Expired` from `now ≥ expires_at`, by the clock, or once its expiry is recorded (`KeyRecord::expired`, as admission decides it); otherwise `Active` |
| Revoked | `revoked_at` is set; the row stays, so every `key:` emitter names a row (D35). Revoking a revoked key succeeds and keeps the first time |
| Order | Keys list newest first by `seq`, a counter assigned under the write lock, so keys made in the same millisecond never tie. A page holds 100 keys unless asked otherwise, 1,000 at most; its cursor is `<incarnation token>.<seq>`, as event cursors are |

**Guarded creation and recovery (D135).** Set `if_label_absent` and provide a label to
create a key only when that exact, case-sensitive label is free in the environment incarnation.
The write transaction validates the caller and request, checks for a label match, then checks
capacity and inserts. An unrevoked key of any origin with a matching label and no recorded expiry
causes `Conflict`, even at capacity, regardless of its scopes, creator or expiry time. Competing guarded creates
cannot both insert while the label is held. Revocation or recorded expiry releases that key’s hold
permanently. A key with an elapsed but unrecorded expiry still holds it, since a clock step
back could make the key usable again. Ordinary creates permit repeated labels.

The successful insert delivers the secret once. If the caller loses it, use `list_keys` with
the same `label` to find the key and revoke it before creating a replacement. Filtering uses
exact labels before pagination and includes revoked and expired keys. Keep the filter when
following a cursor. For remote calls, use a server that supports D135 before sending these
fields. Older Protobuf servers can ignore them and perform an ordinary create or return an
unfiltered page.

**Admission.** Every call that carries no grant runs, in order: no key, or an empty one → `Unauthenticated`; `parse`; `lookup_key(id, env)`, a read-only lookup with no cache (D45) that then reads now, both under the control plane's lock, so no recorded expiry falls between them; `verify` at that now, and `record_expiry` when `Refused::newly_expired()` is true; `admit` against `required_scope(op)` (D37). Only then does the handler run, and it reaches the ledger only through `ledger(&Authorized)` and the key records only through `keys(&Authorized)`. `Authorized`, the proof of admission, is private to the engine, and its field private to the admission module (TEN-1). Admission's one write is that flag. Of an open `Engine`'s methods, besides `close` and `close_with_state`, only the host's `health` and `faulted`, and the engine's own `fire_due` and `drive_timers`, reach either without a key: the first two reach no event and no key record, and the timer work reaches no key record, reads the ledger's next deadline and state, and submits only `Command::Fire`, as `SubmitAs::engine()` (D171, D179); an embedder's call is admitted without one, as below.

**The embedder's call.** `Engine::embedder_call(name)` gives the embedding process a `Call` that carries a grant in place of a key: a value of a type private to `ironflowx-operations`, holding `SubmitAs::embedder(name)` and the engine's `EnvRef`, so no other crate can build one (a `compile_fail` proof), and a door, which builds a `Call` only from the key a request presents, cannot carry one. Admission checks it first: an engine of its environment and incarnation (a copy of its directory included, as for a key) admits it as a caller with every scope and no expiry, with no key, no lookup and no write; another engine's, or a grant of any other type, is `Unauthenticated` "invalid grant". What its call writes is attributed `embedder:<name>`: its events' `emitted_by`, and a key it creates, whose `created_by` names it. A revoke stores no revoker, for a key or an embedder. `whoami` answers it with every scope, no expiry and no `key_id`. It is never revoked and never expires: any engine of the same environment and incarnation admits it, so an embedder keeps no secret on disk to stay in across restarts, as a seed does ([Engine open](#engine-open)). Only the embedding process holds one, and dropping it ends it (D121). A name `SubmitAs::embedder` refuses, `engine` among them (D165), is an error from `embedder_call` itself.

**Recorded expiry sticks.** A key is expired when `now ≥ expires_at` or its `expiry_recorded` flag is set (D42). The flag is set, once, when the key is refused as expired with a matching digest and not revoked (`record_expiry`), or when a key change finds its calling key newly expired, in that change's transaction. A key whose expiry was recorded is never accepted again, whatever the clock does later, across restarts too. If recording fails, the call still gets the one uniform refusal, but nothing is recorded, unless its commit is unsettled and lands (D48): until the unsettled commit lands or a later refusal records it, a clock set back can accept that key again. A clock that runs ahead and is corrected expires for good only the keys refused while it ran ahead; a recorded expiry does not spread to the keys a key created, so a child can stay usable until its own expiry. `list_keys` reports status by the clock and the flag and records nothing, so a key listed as expired can list as active again after the clock is set back. Event time is never compared with key time (LED-1).

**Revocation and calls in flight.** A revoke, or the revoke a seed's rotation makes, which has no calling key, takes effect when its transaction commits: a call whose `lookup_key` runs after it is refused; a call that read the key before may finish. `insert_key` and `revoke_key` take the write lock, read now, then read their calling key's record again and `recheck` it: a key revoked or expired by then changes no key, except that a newly expired one has its own expiry recorded, and the call is `Unauthenticated` (D43). An embedder's call has no record to read again (D121). No lock spans the control plane and the ledger, so an emit admitted before a revoke may still commit after it. Key and identity operations do not touch the ledger, so they keep working while it is `Unavailable`. Cancelling a key change only drops its answer: once it is admitted it can still commit, also after `close` has begun, which waits for it and returns only then. A created key's secret is then lost and its slot held: list the keys and revoke it.

| Operation | Scope |
|---|---|
| `emit`, `emit_batch`, `put_function`, `start_run`, `fork_run`, `relabel_run` | `write` |
| `get_event`, `list_events`, `list_environments`, `get_function`, `list_functions`, `get_run`, `list_runs`, `get_run_journal`, `explain_run` | `read` |
| `whoami` | any valid key |
| `create_key`, `list_keys`, `revoke_key` | `admin` |
| `claim_run`, `begin_step`, `complete_step`, `fail_step`, `complete_run`, `fail_run`, `heartbeat`, `release_run` | `execute` |

An embedder's call holds every scope, so every operation admits it (D121).

## Errors

The kind is contract. Nine messages are contract too: `event name is required`, `event data exceeds maximum size`, `batch size {n} exceeds maximum of 100`, `event not found`, `authentication required`, `invalid API key`, `missing scope: <scope>`, `key limit reached` and `key not found`. Other messages are not.

| Kind | When | Retry |
|---|---|---|
| `Invalid` | A rule refused the request, or one batch item; or `create_key` with more scopes than the creator, an expiry not after now or later than the creator's, or a bad label or no label with `if_label_absent`; or `list_keys`, `list_functions` or `list_runs` with a cursor that does not decode or names another incarnation | No: the same request is refused the same way, unless it names an expiry that a clock set back makes valid |
| `Invalid` | Through a door, before the key is read and whether or not the engine is open: a request the wire cannot carry ([Proto](#proto)). From the proto client, before it sends anything: the same, an expiry outside years 0001–9999, a value of a `json_text` field that is not UTF-8, on any item of a batch too, or a `BeginStep` with both `sleep_seconds` and `sleep_until`, with the reason `sleep_out_of_range` | No |
| `Invalid` | Event data or metadata whose JSON object repeats a key, at any depth or after unescaping: `event data is invalid: repeated key at line L column C`, or `event metadata is invalid: …` | No |
| `NotFound` | No event has that ID or idempotency key, or the ID does not parse: `event not found` | No |
| `NotFound` | `revoke_key` with an ID that does not parse or names no key in the environment: `key not found` | No |
| `NotFound` | `get_function` or `start_run` naming no function: `function not found`; a call that names a run by an ID that is unknown or does not parse (`get_run`, `get_run_journal`, `explain_run`, `relabel_run`, and `fork_run` of its source), or by a lease that names no run or does not parse: `run not found` | No |
| `Unknown` | The append's outcome is unknown; the ledger is now `Unavailable` | An `emit` after reopen, only if it has an idempotency key; an `emit_batch`, only if every item has one. On the retry, a valid item whose key is already stored returns its original event, a new key stores one event, and a refused item is refused again. An item without a key may store a second event, so check first. The hint says which: of an `emit` by whether it has a key, of an `emit_batch` both. Any other operation that appends, after reopen and as its own hint says: a put only if its definition should still replace the current one; a start again with its idempotency key ([Starting a run](#starting-a-run)); a fork again with its key where both attempts reach an engine that takes fork keys ([Forking a run](#fork-keys)); a start without a key, and any other fork, once what landed is checked; a relabel once the run is read; a claim again; a call that names a lease as it was sent, which repeats no work |
| `Unavailable` | The ledger failed (append, fold, read store, a panic of its writer or of a read's query, or a read that finds its runtime shut down before its query ran) and refuses every call until it is reopened. Reads waiting at the gate end with it | After reopen |
| `Unavailable` | A control-plane read or write failed during admission or a handler: `lookup_key`, `environment`, `list_keys` or a key change. The call fails closed and changes nothing, but for an [unsettled commit](#after-a-failed-open-or-change) (D48), so the hint of a `create_key` whose transaction failed says to list the keys before the retry, and to list them again after a reopen; the engine stays open (D44). A failure to record an expiry is not this: the call keeps its uniform refusal. A `create_key` whose answer was lost may have committed. Once a call has panicked under the control plane's lock (a host `Clock` that panics), every later call that reaches the control plane answers so until the engine is reopened, though its hint still says at once | Yes, at once; a `create_key` whose transaction failed, once the keys are listed, which show an unsettled one only after a reopen; after such a panic, after reopen |
| `Unavailable` | Through a door, the engine is not open yet: every call the wire can carry, with the hint `the engine is starting` or, while stopping, `the engine is stopping` and the reason `engine_stopping` ([Refusal reasons](#refusal-reasons)) | Yes |
| `Unavailable` | From the proto client, any call whose connection never opened, a server whose certificate is not trusted included: nothing ran | Yes |
| `Unavailable` | From the proto client, a `ListRuns` page by `code` that decoded but holds a run on another code label, as an engine that ignores the field answers ([Execution rules](#execution-rules), D139): `the engine listed a run on another code label than the one asked for`, hint `an engine from before ListRuns' code ignores it: upgrade it` | Yes, but the client refuses again, against an engine that ignores `code`, whenever a page shows another label, and a page taken can lead to one refused: upgrade the engine before relying on pages by `code` |
| `Unavailable` | From the proto client, a read that no engine answered ([Wire](#wire), rule 2): the connection dropped, no answer by the client's timeout, a proxy's error, or an answer that does not decode or is over 16 MiB. The message names the HTTP status, the system's error where no answer was read, by its kind or by its number where std names no kind, the Connect code, or that the answer does not decode, and nothing of the body, which can hold event data | Yes |
| `Unknown` | From the proto client, `emit` or `emit_batch` in any of the cases of the row above; or a batch answered with another number of results than it has items | At once, but only with the same idempotency key, on every item of a batch; without one, check first. The hint says which, as the engine's own does |
| `Unknown` | From the proto client, `create_key` or `revoke_key`, likewise | A `revoke_key`, at once: the hint says so, and that a key which revoked itself is refused. A `create_key` once the keys are listed; after a reopen, list them once more. Its hint says so |
| `Unknown` | From the proto client, any other operation that changes state (`Operation::changes_state`), likewise | By the engine's own `Unknown` row for that operation, with no reopen to wait for; its hint says which. A keyed fork is sent again with its key only where both attempts reach an engine that takes fork keys ([Forking a run](#fork-keys)) |
| `Unauthenticated` | No key, or an empty one: `authentication required` | No |
| `Unauthenticated` | A malformed key: `invalid API key`, with the key format in `hint` | No |
| `Unauthenticated` | A grant that is not an embedder grant of this engine's environment and incarnation: another environment's or incarnation's, or a value of any other type: `invalid grant`, no hint (D121) | No |
| `Unauthenticated` | An unknown key ID, a wrong secret, a revoked or expired key, or a key of another environment or incarnation: `invalid API key`, the same answer for each, with no hint, whether or not recording an expiry failed (D29, D30). Also a key change whose calling key was revoked or expired before its transaction (D43) | No |
| `PermissionDenied` | The key lacks the operation's scope: `missing scope: <scope>`, with `hint` saying to create or use a key with that scope (D31) | No |
| `ResourceExhausted` | `create_key` when 1,000 created keys hold a slot: `key limit reached`, with `hint` saying to revoke keys, expired ones first (D44) | After a revoke, or once an expiry is recorded |
| `ResourceExhausted` | `put_function` past a cap of [Functions](#functions): 20 functions an event name triggers, with a hint that names the event, or 1,000 an environment holds | After a put of one of the 20 without that trigger; the environment's cap stays |
| `ResourceExhausted` | From the proto client: a request over 16 MiB, which it does not send; or `resource_exhausted` without the engine's own error ([Wire](#wire), rule 4). No hint | No: a request too large stays so |
| `Invalid` | From the proto client: `invalid_argument` or `out_of_range` without the engine's own error ([Wire](#wire), rule 4) | No |
| `Internal` | From the proto client: `unimplemented` without the engine's own error ([Wire](#wire), rule 4), with the hint `the engine is older than this client` | No |
| `Conflict` | A guarded `create_key` finds an exact label on an unrevoked key without recorded expiry in this environment incarnation (D135) | No, until revocation or recorded expiry releases the matching label |
| `Conflict` | The state a call relies on no longer holds (D106). Of a call that names a lease, an executor must stop: a lease that is not its run's current execution, one another key holds, or a call of an execution that is over, its run ended or queued again without it, that has nothing to answer ([Execution rules](#execution-rules)). Of `start_run` or `fork_run`, the idempotency key started or forked a run of another function: reason `idempotency_key_other_function`, hint `use another key` ([Starting a run](#starting-a-run), [Forking a run](#fork-keys), D102). The hint says which | No |
| `Conflict` | Of `relabel_run`: the run has ended (reason `run_ended`), or, with `if_unheld`, the label would change and an execution holds the run (reason `run_held`) ([Relabel](#relabel)) | An ended run, no: its hint offers a fork while its journal has room for one (D188). A held one, no, until no execution holds it |

| Kind | `retryable` | Exit | Connect code |
|---|---|---|---|
| `Internal` | false | 1 | `internal` |
| `Invalid` | false | 2 | `invalid_argument` |
| `Unauthenticated` | false | 3 | `unauthenticated` |
| `PermissionDenied` | false | 4 | `permission_denied` |
| `NotFound` | false | 5 | `not_found` |
| `Unknown` | false: whether to send it again is the operation's, by the `Unknown` rows above; the hint says which | 6 | `unknown` |
| `ResourceExhausted` | false: something must change first | 7 | `resource_exhausted` |
| `Unavailable` | true | 8 | `unavailable` |
| `Conflict` | false | 9 | `failed_precondition` |

`ErrorKind::retryable()` is true only when the same request, sent again unchanged, may succeed and stores no second event (D70). `OpError::hint`, when there is one, says what to do; "retry at once" is wrong after a call panicked under the control plane's lock (above). `retryable()` promises no second event, not no second key: a `create_key` that answered `Unavailable`, as one that answered `Unknown`, may have stored its key, whose secret is then lost; its summary in the proto and its hint say so. List the keys before sending it again, and again after a reopen: a key whose commit is [unsettled](#after-a-failed-open-or-change) (D48) is listed only then, if it lands. Revoke the one no holder has.

`ErrorKind::exit_code()` is the exit code of a process that ends with that kind; 0 is success. `Internal` is a server fault (D69), or, from the proto client, an engine without the operation; no operation of the engine answers it yet.

### Refusal reasons

`OpError::reason` is an optional stable snake_case code (D134). Match a known reason to
handle a particular refusal and fall back to the kind for missing or unfamiliar codes. Older
senders omit the field. The wire preserves a reason in top-level errors and item errors alike.
The kind still determines the Connect code, retryability, and exit code. The message and hint
are for people. A refusal carries a reason only where a row below gives one. A reason contains
no values from the request.

| Operation | Reason | Rule |
|---|---|---|
| `check_emit`, `emit`, `emit_batch` item, `put_function` trigger | `name_required` | Empty event name |
| Same | `name_too_long` | Event name exceeds `MAX_EVENT_NAME_BYTES` |
| Same | `name_empty_segment` | Event name has an empty dot-separated segment |
| Same | `name_invalid_character` | Event name contains whitespace or a control character |
| Same | `name_reserved` | Event name belongs to the engine |
| `check_emit`, `emit`, `emit_batch` item | `data_too_large` | Event data exceeds `MAX_DATA_BYTES` |
| Same | `data_not_utf8` | Event data under a content type is not valid UTF-8 |
| Same | `data_nul` | Event data under a content type contains NUL |
| Same | `metadata_too_large` | Event metadata exceeds `MAX_METADATA_BYTES` |
| Same | `metadata_not_object` | Event metadata is valid JSON but is not an object |
| Same | `version_out_of_range` | Event version is outside 1 through 2,147,483,647 |
| `check_emit`, `emit`, `emit_batch` item, `start_run`, `fork_run` | `invalid_idempotency_key` | An idempotency key is empty, exceeds `MAX_IDEMPOTENCY_KEY_BYTES` or contains NUL |
| `start_run`, `begin_step`, `complete_step`, `complete_run` | `value_too_large` | A run or step input or output exceeds its byte limit |
| `check_emit`, `emit`, `emit_batch` item (data and metadata), `start_run`, `begin_step`, `complete_step`, `complete_run` | `json_duplicate_key` | A JSON object repeats a decoded key at any depth |
| Same | `json_nul` | A decoded JSON key or string contains NUL |
| Same, except event metadata | `data_reserved_key` | A top-level object key is `$redacted` |
| All of the JSON fields above | `invalid_json` | The JSON validator refuses the bytes for another reason, such as malformed syntax, invalid UTF-8, an out-of-range number or excess nesting |
| `emit_batch` (whole call) | `batch_too_many_items` | The number of items exceeds `MAX_BATCH_EVENTS` |
| Same | `batch_too_large` | The combined data and metadata of items that pass item validation exceed `MAX_BATCH_BYTES` |
| `emit`, `emit_batch` (whole call), through a door | `content_type_unknown` | A content type that is not `text/event-stream`, `application/json` included: the wire's conversion refuses it, with a hint, so `check_emit`, which takes the request already converted, never does |
| `relabel_run` | `run_ended` | The run has completed or failed (`Conflict`) |
| Same | `run_held` | `if_unheld` is set, the label would change, and an execution holds the run (`Conflict`) |
| `get_run` | `wait_without_seen_journal_length` | `wait_seconds` in a claim's range and above 0, without `seen_journal_length`: `Invalid`, `a wait needs the journal length the caller last saw`, hint `read the run, then wait from its journal_length` |
| `get_run_journal` | `position_out_of_range` | A `position` of 0 |
| `fork_run` | `from_step_out_of_range` | `from_step` is outside 1 through 1,001 |
| Same | `steps_not_recorded` | A step before `from_step` has no recorded outcome |
| `begin_step` | `sleep_out_of_range` | `sleep_seconds` outside 1–31,622,400, `sleep_until` more than that many seconds ahead, or both ([Sleep](#sleep)) |
| Same | `sleep_with_step_fields` | A sleep with `once`, an input or `timeout_seconds` |
| `start_run`, `fork_run` | `idempotency_key_other_function` | The key started or forked a run of another function: `Conflict`, `this key made a run of another function`, hint `use another key` |
| `claim_run`, and through a door every operation | `engine_stopping` | The engine is stopping, so a client claims no more (D192): a claim once the engine drains (`Engine::begin_drain`), `Unavailable`, `the engine is stopping`, hint `claim again once the engine is back`, while every other call is still served; and any call once the door has stopped serving, as its host drains or closes, `Unavailable`, `the engine is unavailable`, hint `the engine is stopping`. A door that has not opened yet, hint `the engine is starting`, names no reason |

The listed reasons accompany `Invalid`, but where a row names another kind. Validation reports the first refusal under the
existing rule order. An otherwise valid repeated event idempotency key still returns the
original event ID as a successful duplicate.

## Commit and read

1. The writer processes one submission at a time (D15). Up to 16 more can wait in its queue. A submit waits asynchronously for a slot. Cancelling before admission leaves no job for the writer. Cancelling after admission, or timing out, only drops the answer: the write can still commit. Its outcome is unknown to the caller, so retry with the same idempotency key; no reopen is needed. For each submission it reads the event clock and calls `decide` against the read store, drawing IDs from a UUIDv7 generator.
2. Nothing to append (all refused, or all duplicates): it answers at once.
3. Otherwise it appends one record holding every new event, and the runs they create ([Execution rules](#execution-rules), "Creating runs"), and waits for the log's fsync, off the async threads. Each new event takes the next event sequence, from 1, in input order.
4. It publishes the new committed head to the read gate, then acknowledges. Then it folds the record, before it takes the next submission, so the read store holds every earlier record when `decide` runs.
5. A read snapshots the committed head when it arrives and waits until the applied position reaches it. So it sees every write acknowledged before it arrived, whoever made it.

If the writer panics, submissions still queued or being decided return `Unavailable`. A submission whose append began and lost its reply returns `Unknown`. Cancelling a read only drops its answer: a query that has started runs on, and fails the ledger if it panics or the read store fails.

**A ledger fault** is signalled, so a host needs no traffic to learn of it. `faulted` resolves once, when the ledger becomes `Unavailable`, whichever way it failed ([Errors](#errors)) and whether or not a call waits for an answer; at once if it has failed already. The future holds nothing of the ledger or the engine. It resolves for no refusal and no control-plane failure, and a close is no fault: what is pending when `close` begins resolves only if the ledger fails before `close` returns, as by the fold it finishes or a panic as the writer ends, and after that stays pending for good. A drop without `close` is the same. So once `faulted` resolves the ledger failed, and a host that closes its engine stops waiting for it. The engine does not reopen itself: the host closes it and opens it again.

`Engine::health` reports each part alone, as it was when read: the control plane by one read of the environment, which reads no key record, and then the ledger's state, so a ledger that failed meanwhile shows. It waits for the control plane's lock, which a key change waiting for another process's write lock holds for seconds. It has no deadline: a host that needs one sets it, and `ironflowx serve` sets none. A failed control-plane read leaves the engine open, and a later one may succeed, unless a call panicked under the control plane's lock ([Errors](#errors)).

The committed head and the applied position are exclusive positions: one past the last record, as the log's watermark is.

## Open

`open` syncs the parent of each directory it creates. It takes the ledger lock before opening the log and then the read store.

| Directory state | Result |
|---|---|
| Empty or missing, or holding neither a log nor `read.db`, whatever else it holds | Creates the log and appends the genesis record (format version, environment ID, incarnation token) at position 0, then creates `read.db` and folds it; ready |
| Log, genesis matches the `EnvRef` and format | Runs SQLite's `quick_check` over `read.db`, so open takes longer as it grows, and checks that the record ID `meta` keeps matches the ID of the log's record at the applied position less one, whatever that record holds (D117); a store that holds only the genesis record keeps none. Rebuilds on either failure. Replays one record at a time from the applied position, and appends nothing |
| Log, genesis differs in environment ID or token | `OpenError::WrongIncarnation` |
| Log, genesis differs in format version, or the log's own format is unsupported | `OpenError::Format` |
| `read.db` missing, without `meta`, unreadable, its tables damaged (one an engine from before the relabel made lacks `event_idempotency`, and such an engine rebuilds this one too, D153; one 0.5.0 or a 0.6 build before the rename made lacks `function_triggers`, and such an engine rebuilds this one too, D182), `meta` disagrees with the genesis record, or `meta.journaled` trails its applied position (a 0.4 binary folded into a store of the same schema, D143) | Deletes `read.db` and its `-wal` and `-shm` files, rebuilds from position 0 |
| Empty log and an existing `read.db` whose applied position cannot be read | `OpenError::Io` preserves the store for inspection |
| Empty log and a readable `read.db` with a positive applied position, for any incarnation | `OpenError::Corrupt` before writing genesis or replacing the store |
| The log ends in a torn last frame, after a crash | The log truncates it; opens with the records before it |
| `read.db` names this environment and its applied position is beyond the log's watermark | `OpenError::Corrupt`, before a genesis record is written: the fold follows fsync, so the log lost durable records: an older copy of the log restored, or, after a crash, a bad last frame the log truncated as a torn tail (a crash writes no close frame, so nothing after it shows it was acknowledged). Without `read.db`, that last record is lost unreported |
| A replayed record carries another token or format, or does not decode | `OpenError::Corrupt` |
| The record at position 0 is not a genesis record | `OpenError::Corrupt` |
| The log reports corruption (including a bad frame in its newest segment with a later record or a close frame after it), a gap or a foreign segment | `OpenError::Corrupt` |
| Another process or `Ledger` holds the directory | `OpenError::Locked`, including on sealed logs. The OS releases the ledger lock when the process exits |
| Any other I/O failure | `OpenError::Io` |

`open_existing_blocking` answers `OpenError::Missing` for a directory that is missing, or whose log is missing, has no segment or holds no record, whatever `read.db` beside it holds, and for a log that begins with a record of events instead of a genesis record, unless the `read.db` beside it is ahead of it, which is `Corrupt`. It creates neither the directory nor a genesis record. For any other directory the table above applies.

`Ledger::open` does not recognise an engine's root: opened there, it makes a ledger, and the engine answers `NotAnEngineRoot` while that ledger's `log/` is there.

The genesis record is the directory's identity; `read.db` is derived state and never trusted over it. The log binds every segment to one log ID, so a segment from another log does not open.

Dropping a `Ledger` without `close` stops the writer after the submission in hand; queued submits, never decided, end `Unavailable`. The drop joins the writer, so it blocks, and the lock is released before it returns; async code calls `close`. Dropping an `Engine`, or an `Opened`, without `close` drops its `Ledger` the same way, then releases the root.

### When open answers `Corrupt`

`Corrupt` is for a person to resolve; the ledger never repairs itself. It comes from one of three places, and all look the same to the embedder:

- **The log refused.** The segment log found damage it will not truncate on its own.
- **The ledger refused.** The log opened, but `read.db` names this environment and has folded records the log no longer holds, or the log is empty and any `read.db` records progress; then `read.db` is the last copy of those events. The fold runs only after fsync, so the log lost acknowledged events: after a crash, a bad last frame the log truncated as a torn tail (a clean close writes a close frame that proves the records before it; a crash writes none, so the log cannot tell damage from a torn write), an older copy of the log restored, a deleted segment, or a lossy repair (below).
- **The ledger refused a record.** The log is sound, but a record in it is not one this ledger wrote: another incarnation's token or format, a record that does not decode, or no genesis record at position 0.

Steps, with the embedder stopped:

1. **Copy the whole directory** before changing anything.
2. **Ask the log:** `segment-log-server repair verify` on `<dir>/log`. The `repair` subcommands, flags and exit codes are in the segment log's [Operator repair](https://github.com/ironflowx/segment-log/blob/v0.4.1/docs/architecture/api.md#operator-repair) section, the only source for them.
3. **If verify reports damage**, the log refused. Only damage in the newest segment is repairable: run `repair truncate`, a dry run that prints the plan, then apply it.
   - **Lossless plan:** reopen the ledger. It replays and opens.
   - **Lossy plan:** acknowledged records are dropped and the tool needs `--drop-acknowledged`, which leaves the log sealed. Go to step 4, then read the note on a sealed log.
     The segment log's repair class F ([segment-log ADR 0068](https://github.com/ironflowx/segment-log/blob/v0.4.1/docs/decisions/0068-open-refuses-damage-with-acknowledged-groups-after-it.md)) is a bad frame in the newest unsealed segment with a later record or a close frame after it. Its plan is always lossy: apply it with `--drop-acknowledged`. The tool refuses it (exit code 3) when the damage is in the second-newest segment, when the second-newest segment lacks its closing run, or when the seal run would reach the last acknowledged record after the cut and that record is a group frame; then restore from a backup. When the proof after the cut is a close frame, which every clean `close` writes, the plan can apply; it first copies that close frame past the seal run only when the run would overwrite it. The segment log's section above is the authority on these cases.
   - **Other damage** (an older segment, the headers) is not repairable: restore the directory from a backup.
4. **If verify is clean**, first check that the writer is not older than the directory, before restoring or deleting anything. An older writer that refused may have left a partial rebuild whose applied position is lower, which weakens the next loss check: use the step 1 copy, taken before it opened, not the directory it touched (D153). The check: a writer from before an entry kind the log holds refuses its record (v0.4.0 stops at an event with a content type, kind 20, or a fork, kind 21; a writer from before the relabel at a kind 22, D153). A writer before 0.7.1 can also answer `Corrupt` when it rebuilds `read.db` from a sound log whose sealed segment holds a clean close: 0.7.0 did, after one 70,000-byte event, a clean stop and a roll, whether 0.7.0 or 0.7.1 wrote the log, and 0.7.1 read every event of both. Reopen the directory, unchanged, with a writer that reads every kind in it, 0.7.1 or later. Otherwise, or after a lossy repair, the ledger refused. Prefer restoring the directory from a backup at least as new as the last acknowledged emit. To accept the loss instead (if the log was empty, the step 1 copy of `read.db` is the only copy of those events: keep it), delete `<dir>/read.db` and its `-wal` and `-shm` files and reopen: the ledger rebuilds the read store from the log as it now is. This deletion is the one step that accepts lost events.
5. **If it still answers `Corrupt`** after the deletion, the ledger refused a record: rebuilding cannot get past it. Restore the directory from a backup taken before that record was written. The step 1 copy holds the same record and will not open; keep it for inspection.

A backup is a copy of the whole directory (of an engine, its whole `<root>`), `-wal` files included, taken while it is closed. Restoring an older `control.db` undoes the revokes and recorded expiries made since, so a key that was valid in the backup and revoked since may work again: revoke it again.

After accepting a loss, the lost events are gone for good, and so are their idempotency keys: a client's keyed retry stores a new event instead of returning the original. New events reuse the lost event sequences, so a cursor issued before the loss can page into events stored after it.

A sealed log, after a lossy repair, opens and reads until the first emit that appends. That append fails the ledger: the emit answers `Unavailable`, and so does every later call, reads included, until it is reopened (D19). An emit that appends nothing, a duplicate or a refusal, is answered as usual. Serve a sealed ledger read-only: do not emit to it. Foundation cannot unseal it. To take writes again, create a new environment (`new_env_ref`) in a new directory; foundation moves no events into it.

`WrongIncarnation` and `Format` are not damage: the `EnvRef` or the build does not match the directory. Open it with the `EnvRef` it was created with, or with a build that reads its format.

## Engine open

`Engine::open` borrows the seed. After it returns, the host can move the same `Secret` into
`Call::with_key` to authenticate a call (D132).

`Engine::open(root, clock, seed)` runs these steps in order (D32):

1. Parse the seed, if it is given one: a malformed seed is `MalformedSeed`, which names the key format and never echoes the seed. Nothing is read.
2. If `root` holds a directory `log/`, it is a ledger, not an engine root: `NotAnEngineRoot`. Nothing is created.
3. Create `root` if missing, open or create `<root>/engine.lock` and take its OS lock, held until `close`. Another holder: `Locked`. The file is never deleted, so every contender locks the same one.
4. Read the bootstrap state of `control.db` without creating it, refusing another format first; delete a leftover `ledgers/.staging/`, which never holds anything acknowledged; classify the root by the table below.
5. Run the open of that kind.

| `control.db` | `ledgers/` | Result |
|---|---|---|
| Another format version | | `Format` |
| Not a control plane | | `Store` |
| Missing, with nothing in it, or never bootstrapped | Missing, or empty but for staging and plain files | A bootstrapping open |
| Missing, with nothing in it, or never bootstrapped | Holds anything else: a ledger directory, or a symbolic link | `Orphaned`: the control plane was lost |
| An unmarked bootstrap | Anything | A finishing open |
| A marked bootstrap | The environment's ledger missing, emptied or beginning with a record of events, as `open_existing_blocking` judges it ([Open](#open)) | `LedgerMissing`: the ledger was lost |
| A marked bootstrap | The environment's ledger present | A later open; the ledger's [Open](#open) table applies, the `read.db` rebuild included, and its refusals are `Ledger` (a ledger of another environment or incarnation: `WrongIncarnation`) |

An open is one of three kinds (D41):

| Open | Does | `Opened` |
|---|---|---|
| Bootstrapping | `ControlPlane::open`, which creates `control.db` with its schema where it is missing; `new_env_ref()`; `ensure_bootstrap`, one transaction creating the tenant, project and environment named `default`, with fresh UUIDv7s, and the bootstrap key holding all four scopes: the seed if one is given, else a minted key; build the ledger in `ledgers/.staging/`, close it, rename it to `ledgers/<environment-id>/` (D40) and open it there; then `mark_ledger_created`, the last fallible step, so no failure after it can lose the secret (its own commit, unsettled, can: D48) | Without a seed, `minted`: the bootstrap key's secret. With one, `seed: Current` |
| Finishing | Open the ledger at its final name if anything is there, else build it as above; `check_seed`, if a seed is given, which refuses `SeedConflict` before `control.db` is opened to write; `finish_bootstrap`, one transaction that marks, revokes a minted key, whose secret no open returned, and, without a seed, stores a fresh minted key in its place; then `apply_seed`, if a seed is given | `lost_secret` if it revoked a minted key; `minted` if it stored a replacement; `seed` from `apply_seed` |
| Later | `open_existing_blocking` on the ledger; `check_seed`, if a seed is given, as above; then `apply_seed`, if a seed is given | `seed` from `apply_seed` |

**Before the mark, a bootstrapping open that fails tries to undo itself:** it deletes the staging directory, if it can, and, unless something is at the ledger's final name, the rows it inserted, in a transaction that checks they are unmarked. If the ledger is there already, the rows stay; if the undo fails, so do any it did not delete. Rows that stay are an unmarked bootstrap, whose seed, if it was given one, is current; a finishing open completes it. **A finishing or later open undoes nothing:** a failure leaves what it did before failing: on a finishing open, the ledger if it built it, and, if the mark committed, the mark, with the minted key revoked and any replacement stored. The previous seed stays current, unless the failure is an unsettled commit that lands (D48). The engine never deletes a directory at a ledger's final name.

**What a refused open may change:** a layout refusal (steps 1–4, `LedgerMissing`, a ledger of another incarnation) changes nothing but the lock file and the removal of a leftover staging directory. `SeedConflict` changes no key and writes nothing to `control.db` or its WAL, but the ledger opened before it may have rebuilt its `read.db`, or, on a finishing open, been built. A finishing open checks its seed before the mark, so a conflict leaves the bootstrap unmarked. After a crash, or with a damaged ledger, some recovery comes before a refusal can: reading a WAL rebuilds `control.db-shm`, which SQLite derives from it; and a log that has a segment is opened, making its lock files, before its genesis record can be read. As it opens, it drops a torn tail or a torn segment header, which hold nothing acknowledged but for the bad last frame the [Open](#open) table names, and finishes an interrupted roll; closed by the refusal, it may get a close frame. If it holds a record, its `read.db`, if there is one, is opened too, which may checkpoint that file's WAL. No refusal writes a genesis record, but for the ledger a finishing open builds before its `SeedConflict`.

**A cancelled open** may still finish the step it was in. Each step, the ledger's own open and the staging build included, holds the root's lock until it ends and what it made is closed, so no later open runs beside it. It starts no undo: it leaves no bootstrap, an unmarked one or a marked one, as its last commit left it.

**The first secret is returned at most once.** A finishing open that succeeds reports `lost_secret` for the minted key it revoked and, without a seed, returns a replacement; a seeded bootstrap has no minted key, so its seed stays the bootstrap key unless the open is given another. If an open's mark commits, bootstrapping or finishing, and it does not return, since it dies, is cancelled or, finishing with a seed, fails at that seed, or if a mark it answered as failed is unsettled and lands (D48), any minted secret or `lost_secret` it would have returned is lost: no later open reports it, and nothing can tell. A lost secret's key stays listed with origin `Minted`. The host, which knows what it saved, recovers an admin key and revokes that one with it.

**An embedder that restarts keeps its key with a seed, or needs none.** An app that calls the engine only in process can use `embedder_call` instead, which needs no key and no file, and attributes its writes to the app (D121); a seed is for an app that needs a key of its own, as one that calls its engine through a door does. `minted` is returned once, so an app that takes its key from it has none on its next start. Instead: call `generate_seed()`, write the secret to a file only the app's user can read, synced, before the first open, and pass it, read back from that file, to every `Engine::open`. Since the seed is on disk before any open sees it, no open can make a key the app then loses. Keep the file outside the engine's root. An engine bootstrapped without a seed takes one at its next open. [`examples/embed`](https://github.com/ironflowx/foundation/tree/main/examples/embed) does this.

**Recovery.** `recover_admin_key(root, clock)` stores a fresh admin key, with all four scopes and no expiry, of origin `Recovered` and labelled `recovered`, and returns its secret, once (D34). Reaching the data directory is the authority. It is a host's function, not an operation: it takes no engine lock and works with or without a running engine. A running engine looks up and accepts the recovered key on the next call that presents it. With it, revoking the last admin key, your own included, needs no guard.

It is refused, `RecoverError::NotReady`, unless the bootstrap is marked. `insert_recovered` checks that in the transaction that inserts, and an undo checks "unmarked" in its own, so a recovered key is never undone (TEN-14). With no `control.db`, or an empty file with no WAL, it creates and changes nothing; on an unmarked one it waits for a mark under way, which it then follows, and stores no row otherwise. After a crash, a refused recovery can still change what SQLite keeps: reading a WAL rebuilds `control.db-shm`, as for a refused open, and on an unmarked bootstrap, which it opens to write, the WAL is checkpointed into `control.db`. `control.db` in another format is `Store(Format)`. A recovery and an engine's writes wait a bounded time for each other's write lock; the one that gives up fails and changes nothing.

The current seed is the one unrevoked key of origin `Seed`; there is at most one. A seed must parse as a key. The caller owns the secret and controls when it is dropped. Only the parsed key ID and digest go on to the open steps (D132). `apply_seed` runs in its own transaction, on a finishing or later open, after the ledger opens, so a failed open rotates no seed, but for an unsettled commit (D33, D48, TEN-9):

| Seed | Result | `Opened.seed` |
|---|---|---|
| None | Nothing changes | None |
| The current seed | Nothing changes | `Current` |
| A revoked seed, same key ID and digest | Nothing changes; it stays revoked, since a revoked key never returns | `Revoked`: the host should warn |
| A seed with a new key ID | Revokes the current seed, if any, and inserts the new one, with all four scopes and no expiry; other admin keys are untouched | `Current` |
| A seed whose key ID is a key with another digest, of another origin or of another incarnation | Refused: `EngineError::SeedConflict`; no key changes | |

### After a failed open or change

SQLite writes a commit to `control.db-wal`, syncs it, then shows it in the WAL index. If it fails after the write, at the sync or after it, the commit answers an error and is rolled back, but its frames are in the file: it is **unsettled** (D48). No open connection sees it. The next open of `control.db` with no other connection on it, an engine's, a recovery's or a refused one's, replays the WAL and may find it landed, whole. Two things clear it first:

- a later write, while a connection is still open, that overwrites its frames. A key change that succeeds on the same engine does, if it writes; one that errors too may leave the first to land, or land itself. A retried open or recovery can be the open that finds it;
- the close of the last connection, if it can checkpoint. While the disk still fails it may not, so no crash is needed.

This holds for every change TEN-11 lists, and for the schema an open creates, which lands empty and is bootstrapped as any empty file. A change that fails before its commit, or at a constraint its commit checks, is not unsettled. What is found when one lands, and what the host does:

- **A bootstrapping open's mark** (`mark_ledger_created`): the bootstrap is marked and no later open reports it. Without a seed, its minted key is active and its secret lost: recover an admin key and revoke the minted one with it. With one, open with that seed again.
- **A finishing open's mark** (`finish_bootstrap`): the bootstrap is marked and no later open reports it. A minted key, if the bootstrap had one, is revoked and, if that open had no seed, its replacement is the active minted key, its secret lost: recover an admin key and revoke it. A seeded bootstrap keeps its seed. If that open had a seed, open with it again.
- **A bootstrap** (`ensure_bootstrap`), its open's undo having found nothing to delete: an unmarked bootstrap, which a finishing open completes.
- **An undo** (`undo_bootstrap`): no bootstrap; the next open makes one.
- **A seed's rotation** (`apply_seed`): the new seed is current and the one before it, if any, revoked. Open with the new seed again; the old one now answers `Revoked`.
- **A created or recovered key** (`insert_key`, `insert_recovered`): an unrevoked key whose secret no call returned. List the keys and revoke it. A key's text holds its ID, so the one to revoke is the one no holder has; where the holders cannot be asked, replace the candidates before revoking them.
- **A revoke** (`revoke_key`): the key is revoked, its `revoked_at` the time the failed call read. Retry the revoke, so that the key is revoked either way.
- **A recorded expiry** (`record_expiry`, or a key change refused as its calling key expired): the expiry is recorded.

Seen with a fault-injecting VFS that fails the WAL's sync (macOS, [#135](https://github.com/ironflowx/foundation/issues/135)); no test in the suite produces it. A power loss and Linux were not tried.

## What is stored

The engine and the ledger set no file modes, so the process umask applies, and encrypt nothing: the host keeps the directory private. On Linux a default ACL of the parent's stands in for the umask, and a setgid parent passes its bit on. On macOS an inherited ACL entry can grant access beyond the mode bits. Who can read it reads every event; who can write it has an admin's authority. A ledger has no delete and no retention.

An engine's data directory, `<root>`:

| Where | Holds |
|---|---|
| `<root>/engine.lock` | The engine's lock file; never deleted |
| `<root>/control.db` (SQLite, WAL, `synchronous=FULL`, `fullfsync`) | `tenants` (id, name, created_at) · `projects` (id, tenant_id, name, created_at) · `environments` (id, project_id, name, token, created_at, ledger_created_at) · `keys` (seq, id, environment_id, environment_token, scopes, digest, origin, created_by, label, expires_at, expiry_recorded, revoked_at, created_at) · `meta` (format version, 2: keys may hold `execute`, which a build of format 1 cannot read, so it is refused as another format; a change to this schema, or to what a column may hold, changes it, D47, D107). Times are `Timestamp`'s `i64` milliseconds (D18); the digest is `KeyDigest::to_stored()`; no last-used time (D38) |
| `<root>/ledgers/<environment-id>/` | The environment's ledger, laid out as below |
| `<root>/ledgers/.staging/` | A ledger being built; deleted by any open that locks the root and reads its control plane |

What a host adds to it, such as `ironflowx serve`'s `admin.key`, is in [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow).

**Where a secret may appear.** An engine's key text reaches only these places: what the host delivers on purpose, the `Authorization` header of a call, and the `CreateKey` answer on the wire. A key's text sent where no key goes is data, as any: a label is stored and listed, and a text that does not decode can be repeated to its sender.

A ledger's directory, `<dir>`:

| Where | Holds |
|---|---|
| `<dir>/ledger.lock` | File used for exclusive ownership of the ledger directory, including during read-store rebuild |
| `<dir>/log/` (segment log) | Position 0: the genesis record, with the ledger's own format version, 3 (a format-1 directory from 0.1, or a format-2 one from 0.2 or 0.3, answers `Format`). Then one record per submit that appends: its envelope (format version, incarnation token, record ID, emitter, event-clock time), then its ordered entries, each with its kind (D112). The record ID is a UUIDv7 the writer draws at the append and replay copies: a copy of a directory keeps the IDs of the records it copied, and what each copy appends next has its own (D117). A record ID that is not a UUIDv7 in its canonical text form does not decode. Kind 0 is an event: its sequence, ID, name, version, key, metadata and data. Kind 20 is an event with a content type: kind 0's fields, then the content type's MIME text; an event without one is still kind 0 (D138). Kinds 1 to 19 and 21 to 26 are execution rules' entries, which `ironflowx-execution` encodes: a function put, a run created with an input, a claim, a step begun, a step completed, a run completed, a lease renewed, a lease lost, a run released, a run failed whose error names no step (10), and, kind 11, a run an event created, with kind 2's fields and its event's ID in place of the input; kind 12 a step failed (its error, then whether a step follows, and the step); kind 13 a run failed whose error names a step (kind 10's fields, then the step's position and name); kinds 14 and 15 are step and run failures without a code (the message and an optional step); kind 16 is a scheduled retry (error with code and step presence and its due time); kind 17 counts a final body failure beside its run failure; kind 18 resets consecutive lost leases when a terminal report names a recorded step failure; kind 19 a start key, its key then its run's ID. Kind 21 stores a fork and its carried ranges; kind 22 a relabel, its run, the label it had and the new one, and one byte, 1 when it ended an execution (D153); kind 23 a function's timeouts, its name, then an optional step timeout and an optional run timeout, a companion that follows the `FunctionPut` of that name in the same record, and kind 24 a run's deadline, its run and the time, a companion that follows that run's creation (D170); kind 23 holds either timeout or both; kind 25 a step's deadline, its run, the step's position and the time, a companion right after that step's `StepBegan` (D174); kind 26 a sleep, its run, the step's position and its due time, a companion that follows the `StepBegan` it adds to in the same record, as kind 19 follows its run's creation (D169). A kind's fields never change once a log may hold it; kind 2 is byte for byte what it was before events created runs and starts took an input or a key, so a format-3 log written before reads the same. A record writes its events first, and reads the two kinds in any order. Binary and length-prefixed; data, metadata, inputs and outputs are the bytes as sent |
| `<dir>/read.db` (SQLite) | `events` keyed by sequence, unique by ID, each with its `emitted_by` and content type (`NULL` for JSON; a store without the column is rebuilt) · `event_idempotency` key → event ID (`idempotency` before the relabel, D153) · `functions` by name, with their policy fields, `put_at`, `put_by`, `run_timeout_seconds` and `step_timeout_seconds` (a store without a column is rebuilt), and `function_triggers` (function, event name), indexed by event name for an emit (`triggers` before the rename that fences 0.6's earlier builds, so an earlier engine rebuilds a store this one wrote, and this one a store an earlier engine made or folded into, D182) · `runs` by ID, unique by sequence, with status, its input or its event's ID (one of the two), creation, due time, execution, lease deadline, length and claimant, leases lost in a row, body failures, retry target, steps begun, the open step, output, error and end, the run and step a fork was made from (`fork_source`, `fork_step`), its `deadline` (a store without the column is rebuilt), indexed by deadline and ID over the runs that have not ended, for fire and `next_deadline`, and `relabelled`, set when a relabel ended its execution and cleared by a claim, and `timed_out`, set when a step timeout ended it and cleared by a claim, indexed for the claim by pair, status, due time and sequence, and again by pair, status, lease deadline and sequence, one index for its queued branch and one its two running branches share, so it reads no ended run; a running run's deadline at or beyond the cutoff, which is the open's time plus the longest lease (15 min), is when it may be taken, so that branch, like the queued one, is read in its index's order with no sort; leases with a deadline before the cutoff, set near or before the open, are read through the index up to the earlier of now and the millisecond before the cutoff, and sorted by when each may be taken, then creation order: after an open, the runs that were running, which claims take as they come due; indexed again for a list by event ID, by function, by function and status, by code label, by code label and status, and by status, each with sequence; open creates the code label's two and the event name's index in a store that lacks them, with no rebuild (D139) · `run_start_keys` key → run ID (`start_keys` before run timeouts, so an older engine rebuilds a store this one wrote, D170) · `carried_step_origins`, by run and position, the run that recorded each step a fork carried ([Forking a run](#forking-a-run); `carried_steps` before step timeouts, and a store without the table under this name is rebuilt) · `steps` by run and position, with name, `once`, input, the execution that began it, its failure count, `sleep_until` for a sleep, the `deadline` its latest begin set, indexed by it over the open steps that have one, `once` or not, for fire and `next_deadline` (a #361 build's store, whose index left out `once` steps and kept the deadlines of steps open when their execution ended, lacks `function_triggers` and is rebuilt, D182; #362's open replaced that index in place, D178), and cleared from an open step when its execution ends, in any way, and its outcome: its output, or its failure's message, optional code and the step it names, position and name, as `fail_step` was told (a store without those columns is rebuilt) · `journal_related`, a journal entry's related run, a fork's or a carried step's (`journal_links` before the sleep, so an older engine rebuilds a store this one wrote, D169) · a run's error also keeps the step it names, position and name · `journal` by run and number: each entry's kind, `at`, `by`, and its kind's fields (a relabel's labels and whether it ended an execution among them), a failure's error whole; a step's input and output stay in `steps` (a store without the table or a column of it is rebuilt) · `meta`: applied position, the last applied record's ID (none while only the genesis record is applied), environment ID, incarnation token, format version, and `journaled`, the applied position as of the last fold that kept the journal. Open rebuilds a store whose tables do not prepare, or whose `journaled` is not its applied position (D143): one written before start keys lacks the table, so it is rebuilt, and gains the list's indexes, which `CREATE` alone gives |

One value is kept outside the ledger: the event time of its open, in memory, which a claim of a `running` run, waiting or not, a relabel's `if_unheld`, an explanation and an open step's effective deadline, in a fire and in `next_deadline`, read (Opening). Leases, deadlines and counts are folded from records.

A record's worst case, on a store within the caps, is an emit of 100 events with 4 MiB of data and metadata, each event triggering 20 functions (RUN-12): 100 × (about 600 bytes of fixed fields and lengths) + 4 MiB, and 2,000 runs of about 360 bytes each, with a deadline of about 50 more where the function has a run timeout, under 5 MiB. `a_full_batch_triggering_twenty_functions_each_is_one_record_under_the_cap` measures its fixture, with the longest names, labels, event name and keys, a run timeout on every function and the 4 MiB all in data: 5,056,720 bytes; another split of the 4 MiB between data and metadata moves it by a few hundred bytes. A fire's worst case is far smaller. Of run timeouts: at most 500 runs, each a `RunFailed` with its error and an end event of its run ID, function, label and error; `a_full_fire_is_one_record_under_the_cap` measures 500 runs of functions with the longest names and labels, attributed to the longest embedder name, at times of 13 digits: 333,232 bytes. A deadline is decimal text in each failure's message and end event, so a time with more digits adds a few bytes a run. Of step timeouts: at most 500, and no end event, each a `RetryScheduled` of 1,306 bytes before framing at its largest, or, for a final timeout, a `StepFailed` and a `Released` of 1,342 bytes together, with a 256-byte name of combining accents (U+0301, which escapes to 7 bytes in the message, the widest escape for its length) held again in the step, at a 13-digit time, and 1,307 and 1,343 bytes at a 14-digit one, both measured (`a_step_timeouts_entry_at_its_largest` in `ironflowx-execution/tests/rules.rs`); a position with more digits adds a few bytes, so 500 of them stay under 1 MiB.

## Proto

Package `ironflowx.v1`, in `crates/ironflowx-proto/proto/ironflowx/v1/`, so the published crate ships it. `build.rs` compiles it with `protox` only when a wire feature is on, and needs no `protoc` and no `buf` (SRV-14). What each release added to it is in `protocol.md`'s [Protocol changes](protocol.md#protocol-changes) (D190).

| File | Holds |
|---|---|
| `identity.proto` | `IdentityService`: `Whoami`, with its request and answer |
| `environment.proto` | `EnvironmentService`: `ListEnvironments`, likewise, and `Environment` |
| `event.proto` | `EventService`: `Emit`, `EmitBatch`, `GetEvent` and `ListEvents`, likewise, `Event`, which is `GetEvent`'s answer, and `EmitBatchItem` |
| `key.proto` | `KeyService`: `CreateKey`, `ListKeys` and `RevokeKey`, likewise, and `KeyInfo` |
| `function.proto` | `FunctionService`: `PutFunction`, `GetFunction` and `ListFunctions`, likewise, and `Function` |
| `run.proto` | `RunService`: `StartRun`, `ForkRun`, `GetRun`, `ListRuns`, `GetRunJournal`, `RelabelRun` and `ExplainRun`, likewise, `Explanation`, flat: `reason` as text and each fact optional, set when its reason has it, with `next[]`, each `Next`'s `request` JSON text, `JournalEntry`, a `oneof` of its twelve kinds, each its own message, `Run`, with its `event_id` or its `input`, `RunSummary`, a listed run with its `event_id` if any and its error as a `ListedError` (its code and `StepRef`, no message), `RunError` (with its `StepRef`) and `RunEnd` (with its error) |
| `execution.proto` | `ExecutionService`: `ClaimRun`, `BeginStep`, `CompleteStep`, `FailStep`, `CompleteRun`, `FailRun`, `Heartbeat` and `ReleaseRun`, likewise, `Claim`, whose `event` is an `Event` of `event.proto`, the run's whole event, or whose `input` a started run's, and the answers' shapes |
| `options.proto` | The custom options, which the generator reads |
| `error.proto` | `ErrorInfo { kind, message, hint, reason }`, the error a call fails with |

| Option | On | Says |
|---|---|---|
| `(ironflowx.v1.cli)` | Method | The command, as words in kebab case: `"events emit"`. Required |
| `(ironflowx.v1.summary)` | Method | One line about it. Required |
| `(ironflowx.v1.example)` | Method | One request, as wire JSON. Required |
| `(ironflowx.v1.json_text)` | Field | A `string` that holds JSON text |
| `idempotency_level = NO_SIDE_EFFECTS` | Method | A read: Connect may call it with GET |

**Generator.** A CLI's `build.rs` gives `generate` the descriptor set, so a proto it refuses is a build that fails (D52). It refuses:

- a method without a `cli`, a `summary` or an `example` (a blank one is none), a `cli` that is not kebab-case words, a `summary` of more than one line, and a command that is another's, or the group another is in;
- an example that is not JSON, that its request's schema does not allow, or that does not decode as the request (SRV-12). The decoder also checks the cardinality of a `oneof`. The schema is JSON Schema 2020-12, with `additionalProperties: false`: no field the request does not have, at any depth. The `GetEvent` request schema requires exactly one selector. A time is in whole milliseconds, and of a `json_text` field the schema asks only a string, whose text it does not read;
- a field, in any message of ours, whose `json_name` is not its own snake_case name (D78);
- `json_text` on a field that is not a `string`, and a type it has no schema for: today bytes, floats, enums, maps and Google's messages other than `Timestamp`.

It does not know the hand-written commands: one that takes a name of theirs, or starts with it, panics each start of a debug build, the tests' included.

Nor does it know a CLI's own flags, those of the `ironflowx` CLI: a scalar field of a request named `help`, `json`, `key_file` or `url` panics each run of its command, likewise.

It writes `cli.rs`: each command with its RPC name, summary, input and output schemas, example, the fields of its request and answer (name, kind, whether a list, default), and its call through `Operations`, which decodes the request from wire JSON.

| Rule | Is |
|---|---|
| Names | `Operation::rpc()` is `<package>.<Service>/<Method>`, and the methods of the proto are those (D49) |
| Field names in JSON | The proto's snake_case names: every multiword field sets `json_name` to its own name (D78). A camelCase name is an unknown field. The generator refuses a field without it |
| Unknown JSON fields | The door ignores them, as protobuf does (D79) |
| A JSON array for a message | Read as the message's fields in the proto's order (`[["read"]]` is `{"scopes":["read"]}`), by the library; then checked as any |
| Event data and metadata | `optional string` fields with `json_text`: the JSON text itself, so bytes, key order and large integers survive every codec (D54, SRV-5). A client sends `"data": "{\"id\": 1}"`; a JSON value that is neither a string nor `null` does not decode. An event's `data` is always there |
| Content type | `optional string content_type` on `EmitRequest` and `Event`: the MIME type as text, `text/event-stream`, or absent for JSON. `data` then holds that type's text instead of JSON, still under `json_text`, which the CLI must not parse for such an event (D138). Rust holds it as the closed `ironflowx_core::ContentType`; an event holding a value this build does not know does not decode |
| Presence | A field whose absence means something is `optional` (`EmitRequest.content_type`, `ErrorInfo.reason`), a message, which has presence without the word (`ClaimRunResponse.claim`, `Claim.event`), or a member of a `oneof` (`BeginStepRequest`'s `sleep_seconds`). An `optional` field that is absent, and in JSON `null`, is `None` |
| 64-bit integers | Strings in JSON, as protobuf prints them: `"version":"1"`. A number is read too |
| A batch item's result | `oneof result { EmitResponse ok; ErrorInfo error; }`: one per item, in their order. `Client` takes no other number of them. A heartbeat's result is the same form, `oneof result { Renewed renewed; ErrorInfo error; }`, one per lease |
| An answer of several shapes | A `oneof`: in JSON, an object with the one field that is set (`{"run":{"attempt":1}}`), and in its schema a `oneOf` of each member required. `BeginStep` answers `run`, `completed`, `failed`, `ended` or `sleeping`. `CompleteStep` answers `completed` or `failed`. `FailStep` answers `retry`, `failed` or `completed`. `FailRun` answers `retry` or `ended`. An `optional` field is no such shape |
| Runs, steps and leases | Inputs and outputs are `json_text`, as event data is. A status is `queued`, `running`, `completed` or `failed`; a lease is `<run-id>.<execution>`; an absent `once` or `final` is false. In `FailRun`, `final` has presence for the `failed_step` check |
| Who emitted | `emitted_by` is the `Emitter`'s text: `key:<key-id>` or `embedder:<name>` |
| Who created a key | `created_by` is the creating key's bare ID, as in 0.3, or `embedder:<name>` for an embedder (D121); a 0.3 client fails to decode a page holding a key an embedder created. `WhoamiResponse.key_id` is `optional`, absent only for an embedder's call, which no door carries, so the proto client treats a door's `whoami` reply with no key ID as undecodable and returns `Unavailable`; a key's call sends and receives the same bytes as in 0.3 |
| Times | `google.protobuf.Timestamp`, RFC 3339 in JSON, in whole milliseconds and in years 0001–9999. What the library reads as one is one: it also takes a `+` in place of the first digit of a part (`2027-+1-15T08:00:00Z`). A stored time outside years 0001–9999, which only an in-process caller or a wrong clock can make, is sent as the nearer bound, `0001-01-01T00:00:00Z` or `9999-12-31T23:59:59.999Z` (D76); the stored value still decides expiry |
| IDs | Strings in their text form; an environment travels as its `EnvRef`'s, `env`, never a bare ID (LED-9) |
| Addresses | The text `project/environment`. The client splits it at the first `/` for `Address::new`, so it prints back exactly, and never makes an ID from it (D75, TEN-8) |
| Scopes | `repeated string`: `read`, `write`, `admin`, `execute`; none asked for is `{read}` (D71) |
| A key's origin and status | Strings: `minted`, `seed`, `recovered`, `created`; `active`, `expired`, `revoked` |
| A created key | `CreateKeyResponse.key`, the one field of any message that holds a key, marked `debug_redact`: built only to send, or to print as the answer of `keys create`, and read once, into a `Secret`, with its ID the answer's `key_id`; its `Debug`, and its view's, print none of it (TEN-3) |
| What the wire cannot carry | `Invalid` before the key is read (D74): both or neither of `GetEvent`'s selectors, a `limit` of 0, a scope that is none of the four, a run status that is none of the four (`list_runs`), a content type that is none it knows (the one such refusal with a reason, `content_type_unknown`, and a hint), a time with a fraction finer than a millisecond or outside years 0001–9999. A text that is not UTF-8, in any field, and a JSON text that is no such time (year 10000, ten fraction digits), do not decode, so they are the library's `invalid_argument`, with no `ErrorInfo`, whose message can repeat the text to its sender. `Client` sends no value of a `json_text` field that is not UTF-8, in a batch's items either, and no `BeginStep` with both sleep fields ([Errors](#errors)) |
| Errors | `ErrorInfo`'s `kind` is the kind's name in snake_case (`permission_denied`). Its optional `reason` is field 4 and readers preserve unfamiliar codes. An `ErrorInfo` of a kind its reader does not know is no such error: what the client makes of its answer is [Wire](#wire)'s rule 2 |

## Wire

A host can merge `rpc_routes(slot)` into its own Axum router and mount `probe_routes(slot)`
where it wants the door's `/health` and `/ready`. `router(slot)` combines them. Axum sends
unmatched paths, including unknown RPC methods, to the host's fallback, with 404 as the default
(D130). The combined router logs requests for unknown RPCs when it serves its default 404.
A default 404 follows the proto client's rule 2 below. A legacy ConnectRPC fallback can still
send `unimplemented`, which the client classifies by rule 4. If the host nests the RPCs at
`/engine`, callers pass the prefixed base URL to `Client::new`, for example
`http://localhost:8080/engine`.

| Part | Rule |
|---|---|
| Protocols | One handler answers Connect (JSON and binary), gRPC and gRPC-Web, over HTTP/1.1 and cleartext HTTP/2. Connect is the documented protocol (D50). No TLS and no compression |
| Key | `Authorization: Bearer <key>` and nothing else: no other header, cookie or query parameter is read (D55). The scheme is case-insensitive (RFC 9110). No header, or `Bearer` with no text, is a call with no key. Any other value (another scheme, a key with no scheme, two `Authorization` headers, bytes that are not text) is a malformed key, answered as such by `Operations`: the door passes on a text no engine accepts, never the value |
| A key no header holds as it is | One with a byte outside visible ASCII is not well formed. The client sends a malformed key in its place, so the engine answers both alike |
| Size | A request body and a message are at most 16 MiB each (`limits::MAX_MESSAGE_BYTES`), so on gRPC and gRPC-Web, whose body holds a 5-byte envelope too, a message is at most 16 MiB less 5 bytes; over either, the library answers `resource_exhausted` and nothing of it is stored. HTTP/1.1 then closes the connection, so a client still sending can lose that answer (`connectrpc`'s own did, of a body of 17 MiB and of 40, not each time): `Client` sends no message over 16 MiB, and answers `ResourceExhausted` itself. `Client` accepts an answer of 16 MiB. A page of events at each limit of the event rules (200 events, 3 MiB, the longest names and keys) is under 3.2 MiB in binary, and in JSON, where escaping can double data and metadata, under 6.5 MiB: a gRPC client with the common 4 MiB receive limit, in its usual binary encoding, needs no setting, and **a Connect JSON client with a 4 MiB limit raises it**, to 16 MiB, as does one of gRPC in JSON (D73) |
| Timeouts | `Connect-Timeout-Ms` is honored; the door sets no deadline of its own, on `/ready` either. How long a connection may take to send a request's head is the host's accept loop's |
| Door | Holds no rule: decode, convert (`TryFrom`), call `Operations` once, convert back (SRV-1). A request that does not decode is `invalid_argument` before its key is read |
| Errors | The kind's [Connect code](#errors), the message, and `ErrorInfo` as a detail, on every protocol. gRPC carries all of it in trailers, the message three times and once percent-encoded, so an error whose trailers pass its client's limit on them loses its `ErrorInfo`, then fails: `connectrpc`'s own client reads a message of 4,096 ASCII letters whole, loses the `ErrorInfo` of 4,096 `%` or 8,192 ASCII letters, and fails at 16,384. No error of the engine is that long. Any other answer without `ErrorInfo` is the library's or a proxy's |
| While opening or draining | Every call the wire can carry ([Proto](#proto)) answers `Unavailable`, hint `the engine is starting` or `the engine is stopping`, the latter with the reason `engine_stopping` ([Refusal reasons](#refusal-reasons)). Wire decoding and conversion still precede the slot check |
| Panics | The dev and release profiles build with `panic = "abort"` (D63). A panic ends the process. A writer panic can abort before it signals a ledger fault. The infallible conversion of a stored value to a `json_text` field, an event's data or metadata or a run's or a step's input or output, can panic on a damaged `read.db` row where the value is not UTF-8. It reports a fixed message with none of the stored bytes. Normal writes validate the text before storing it (LED-5). A restart alone can leave such a damaged row in place |

`Client` speaks Connect binary. **How it classifies a failure** of a call it sent or tried to send (its own refusals are in [Errors](#errors)), by these rules: it tries rule 1, then rule 4, then rule 3, and what none of them takes is rule 2's (D56, SRV-4):

1. The answer is a failure whose body is an error object of Connect's, in UTF-8, with no byte below 0x20, and its first `ErrorInfo` is of a kind it knows: that `OpError`, exactly. Such a body begins with `{` and holds `code`, `message` and `details` and nothing else, `code` and `message` texts, `null` or absent, and each detail an object, with fields of its own or not. The status, the type and the encoding it came with do not matter, nor its code: the detail decides. The engine writes it so, and a proxy that adds a field beside those three, or prints it over lines, loses it: a write is then `Unknown`, a read `Unavailable`.
2. The request may have reached the server and no valid answer came back: the connection dropped, the deadline passed (while it was still connecting, too), a proxy answered with an error, or a success did not decode or was over 16 MiB. `Unknown` of an operation that changes state (`Operation::changes_state`), `Unavailable` of a read.
3. The connection never opened, as the transport's error tells (`is_connect`), not its text: `Unavailable`. A TLS handshake that fails is one that never opened.
4. A Connect code without `ErrorInfo`, from the server's own library: a failure whose body is such an object, of type `application/json` (alone, or with `charset=utf-8`), with no encoding, no detail, and a `message` that is a text, not `null`, if there, that names one, under the HTTP status a Connect server gives that code (its own; `unimplemented` also 404, of a method the server does not have). `invalid_argument` and `out_of_range` → `Invalid`; `resource_exhausted` → `ResourceExhausted`; `unimplemented` → `Internal`, hint `the engine is older than this client`; every other code → rule 2. The engine's own `unauthenticated`, `permission_denied`, `not_found` and `failed_precondition` (`Conflict`) always carry `ErrorInfo`, so without it they are a proxy's, as any other failure is: a bare 401, 403, 404 or 503, a bare `failed_precondition`, or a code under another status. One with a detail, such as `ErrorInfo` of a kind it does not know, is rule 2 too: the library attaches none.

A success that is not Connect's (a 2xx other than 200, or of a type other than `application/proto`) is rule 2's: an empty one would decode as an answer, as an empty one of Connect's does where nothing is required: a revoke's, or a list that holds nothing. A message made from an HTTP status names it; one where no answer was read and the system's error is under the failure, also inside an I/O error a library made around it, names that error's kind, such as `connection refused`, `connection reset` or `address not available` (`EADDRNOTAVAIL`, as when the local ports are used up), or `os error <n>` where std names no kind for its number; any other the Connect code, a TLS handshake the TLS library itself refuses among them, or that the answer does not decode: none holds anything of the body, since what answered may be no engine, and its body can hold a key (TEN-3) or event data. The engine's own error is passed on as it is.

**Known limits**, all of an answer the client cannot tell from the engine's, so that what it says of a call may not be what became of it, a commit included:

- Rule 4 takes a proxy that answers in place of the engine exactly as a Connect server would, status, type and code alike, for one: where it dropped the engine's own answer, a commit it names refused has run. The answer can copy the request, where that holds nothing, as an empty `create_key` does.
- Rule 1 takes any well-formed `ErrorInfo` of a known kind for the engine's: one a proxy forged, cached, or replays from another call.
- An intermediary that copies the raw request, unescaped, having trimmed or replaced its control bytes, into an answer of only `code`, `message` and `details`, can make one of an event's name or idempotency key. A copy that keeps the bytes is told apart: every request that stores an event or changes a key holds one below 0x20, an empty `create_key` aside, and no error the engine's door answers `Client` with does.

With `client-tls`, `Client` calls an `https` URL as it does an `http` one. It trusts the roots of the system's store, so a private authority's works, and reads them once, in `Client::new`; `SSL_CERT_FILE` or `SSL_CERT_DIR`, where set, replaces the store, on macOS too. With no roots, no server is trusted. Without `client-tls`, an `https` URL is `InvalidUrl`.

## Host and CLI

The `ironflowx` binary, `ironflowx serve` with its settings, data directory, `admin.key`, exit codes and server crash test, and the CLI it carries, are built and documented in [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow) (D85). It pins these crates at one foundation commit, by git. Foundation's `conformance` job builds and runs its suite against each foundation change that is not only `docs/` and Markdown, at the app branch `ci/app-ref` names: `main`, or, for a change the app must follow, such as a new operation, scope or error kind, the app's matching branch, until the next foundation change sets it back (D122; `ci/README.md`).

The opt-in `ironflowx-host` crate (D133) takes a bound TCP listener, an open engine and an
Axum router. It mounts the RPCs and probes at independent prefixes and keeps the host's fallback.
The host chooses its signals and can take the engine's `faulted()` future before handing it over.
`EngineReadiness` checks the control plane before the ledger on each probe. `Logged<O>` records
the RPC name, outcome and elapsed time, including cancellation, for each operation the door hands
over. The door records refusals that occur before the operation takes over.

`serve` spawns the engine's timer driver beside its accept loop (D179), so a served engine fires
its timeouts with no request. `ServeHandle::drain` requests shutdown. `close().await` requests it and
waits for it to finish. Shutdown ends claim waits and the driver, closes admission and stops
accepting connections. Active HTTP/1 and
HTTP/2 connections get the configured grace period. At expiry the host cancels the remaining
connections and HTTP/2 streams and waits for their tasks to exit. It joins the driver, whose fault, if
it ended with one, is the host's to see through `faulted()`, then closes the engine, which
waits for ledger and control-plane work already submitted, which can outlast the grace period. Dropping the handle requests the same
shutdown. The runtime must remain alive for it to finish.

[`examples/coffee-shop`](../examples/coffee-shop), a web app outside the workspace, serves an embedded engine with `ironflowx-host` and drives its runs with `ironflowx::proto::Client`; `ci/check.sh` tests it.

Foundation publishes the reusable libraries and the `ironflowx` facade at one version (D125).
0.4.0 first released `ironflowx-execution` (execution rules), `ironflowx-doors` (including the
`http` feature) and `ironflowx-codegen` (build-time CLI generation); 0.5.0 first released
`ironflowx-host` (D164); 0.6.0 adds no crate (D183), nor do 0.7.0, 0.7.1, 0.7.2 and 0.7.3. Every published crate is at the workspace version, and every
requirement on one names it, as the `doc-pins` job checks. Cargo publishes the workspace's library packages in dependency order. The behavior
runner and crash-test harness stay in the workspace for verification.

## Depends on

| Crate | Version | Used | Relied on |
|---|---|---|---|
| `segment-log-core` | Pinned exactly (D16), from crates.io (MIT) | `SegmentLog::open`, `append` → `Pending::wait`, `read(from, max)`, `watermark`, `stream_head` | See below |
| `rusqlite` | A caret range (0.43.x), `bundled` (D26), which compiles SQLite with a C compiler; its `libsqlite3-sys` links `sqlite3`, so an embedder's graph can hold no other version of it | Read store; the control plane | One transaction per folded record; one per control-plane change. `length()` of a blob reads none of its overflow pages (D73) |
| `serde_json` | Pinned exactly (D26); the 127 depth limit is checked against it | Event rules, and through them execution rules' inputs and outputs; `ironflowx-proto`'s wire, to check an explanation's `next` requests are JSON objects, and a relabel's keys and values are the engine's own (D154); `ironflowx-codegen`, to read each example and write each schema, at build time | D12 |
| `serde_core` | A caret range | Event rules' JSON visitor | D12 |
| `uuid` | A caret range; `v7` in `ironflowx-cell` and `ironflowx-operations` only | Event, environment, tenant, project, key, run and record IDs | |
| `getrandom` | A caret range (D26) | `new_env_ref`; a key's secret | OS random source |
| `sha2`, `subtle`, `base64` | Caret ranges | Credentials: the key digest, its constant-time comparison, the key text | Pure: `ci/purity/ironflowx-authz.allow` names everything they pull in, `libc` included (only `cpufeatures`' CPU detection on AArch64 uses it) |
| `zeroize` | A caret range | `Secret` is zeroed on drop | In `ironflowx-core.allow` |
| `tokio` | A caret range (D26) | `spawn_blocking` for open, reads, close, admission and control-plane calls; the submission queue; the read gate and `Ledger::changes`; the answer to a submission; a claim's wait (`time`) and the drain's signal (`sync`); `ironflowx-host`'s accept loop, its connections' tasks and the task that runs the timer driver | |
| `connectrpc`, `connectrpc-build` | Caret ranges (0.9.x), without default features: no gzip, no zstd | `ironflowx-proto`'s wire features and `ironflowx-doors`: the server and the client; code from a precompiled descriptor set | Connect, gRPC and gRPC-Web on the same handlers (D50) |
| `buffa`, `buffa-types` | Caret ranges (0.9.x) | `ironflowx-proto`'s wire features: generated messages, `Timestamp` | |
| `protox` | A caret range (0.10.x) | `ironflowx-proto`'s build, with a wire feature on | Compiles the proto in Rust; `encode_file_descriptor_set()` keeps custom options (D51) |
| `buffa-codegen` | A caret range (0.9.x) | `ironflowx-proto`'s build, with a wire feature on | Names the variable that bounds `connectrpc-build`'s decode of the descriptor set. The build script runs again when a proto file or that variable changes, not at each build: `connectrpc-build`'s own rerun directives are off, since they name the set that the script writes |
| `prost-reflect` | A caret range (0.16.x) | `ironflowx-codegen`: reads the descriptor set and its custom options, at build time | Keeps options it does not know (D52) |
| `jsonschema` | A caret range, without default features: it fetches nothing | `ironflowx-codegen`: checks each example, at build time | 2020-12, `format` checked (SRV-12) |
| `base64`, `http`, `serde` | Caret ranges | `ironflowx-proto`'s wire features: an error detail's value, the client's URL and header, the generated JSON | |
| `axum` | A caret range | `ironflowx-doors`: `/health` and `/ready` beside the RPCs | The door returns its `Router` and the host helper accepts it. A breaking Axum version changes those APIs (D85, D133) |
| `hyper-util` | A caret range | `ironflowx-proto`'s `client`; `ironflowx-host`, which serves each accepted connection with its `server::conn::auto` and shuts it down gracefully at a drain | For the client: the error of a connection that never opened `is_connect`, and no other is; `connectrpc` keeps it as its error's source, and it keeps the system's error in its own chain. With another `hyper-util` than `connectrpc`'s, rule 3 ([Wire](#wire)) would end as rule 2, and the message would lose the system's error |
| `hyper` | A caret range | `ironflowx-host`: its `rt::Executor`, through which the host tracks the tasks of HTTP/2 streams, so its drain waits for them and ends those still running when its grace period expires | |
| `tokio-util` | A caret range | `ironflowx-host`: `CancellationToken`, its stop signals, and `TaskTracker`, the tasks its drain waits for | |
| `rustls`, `rustls-native-certs` | Caret ranges (0.23.x, 0.8.x) | `ironflowx-proto`'s `client-tls`, with `aws-lc-rs`, which compiles C | The roots of the system's store, or what `SSL_CERT_FILE` and `SSL_CERT_DIR` name; none, if there are none |
| `tracing` | A caret range | The door logs calls refused before forwarding them. The host helper logs forwarded calls on completion or cancellation | |

How the ledger uses the log:

- **Options:** `group_byte_cap` 8 MiB (the library's maximum, above the worst case of under 5 MiB, an emit's 100 events and their 2,000 runs with their deadlines), `pending_byte_budget` at least that, `linger` 0, since the writer sends one record at a time.
- **Threads:** the ledger's writer calls `append` and blocks in `wait`, one record at a time. The library writes and syncs each record on a writer thread of its own, and starts threads for its other work, such as the closing run of a rolled segment ([Components](https://github.com/ironflowx/segment-log/blob/v0.4.1/docs/architecture/overview.md#components), [Roll](https://github.com/ironflowx/segment-log/blob/v0.4.1/docs/architecture/overview.md#roll)).
- **Records:** one stream, `events`; the genesis record expects `ExpectedRevision::Empty`, each later one `At(last revision)`. No log key: the ledger keeps its own idempotency.
- **Errors:** `CommitError::Indeterminate` is `Unknown`. `CommitError::Poisoned` and `AppendError::Poisoned` are `Unavailable`. `Sealed` and every other append or commit error cause a fault: `Unavailable` until reopened. The ledger rules out the other errors by construction (`Full`, `TooLarge`, `Invalid`, `WrongRevision`, `KeyConflict`, `PartialRetry`, `Exhausted`).
- **A sealed log:** the ledger never seals one; only the log's operator repair tool does. The library opens it without an error and cannot say it is sealed until an append, so `open` succeeds, reads work, and the first append is the fault above, after which reads answer `Unavailable` too (D19).
- **Names:** the log's `Record`, `Position` and `Committed` types stay private to `ironflowx-cell`. This repo calls them the log record and the log offset; the ledger's own terms are in [`GLOSSARY.md`](../GLOSSARY.md).
- **Durability:** `wait` returns after the record's `sync_data`, which is a full flush on Linux and macOS. Crash durability is claimed on both, the two platforms CI tests. Power-loss durability is unclaimed until the simulator proves it.
- **Close:** `close`, and dropping a `Ledger`, drop the log cleanly, so it writes a close frame after the last record (segment-log format version 4, [ADR 0071](https://github.com/ironflowx/segment-log/blob/v0.4.1/docs/decisions/0071-a-clean-drop-writes-a-close-frame.md)). The upgrade is one-way: once a build on `segment-log-core` 0.2 has opened a directory, a build on 0.1 answers `Format` for it.

The decisions behind this design: [`decisions.md`](decisions.md).
