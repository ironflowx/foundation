# Protocol

What a client of the engine must do. A client is a program that calls the engine's operations over the wire: an **executor**, which claims runs and performs their code, or a caller, which emits events, starts runs and reads them. This page is for whoever writes one, by hand or by generating it. It states what a client does with each answer and links the rule it follows from. The rules themselves are in [`architecture.md`](architecture.md), and this page restates only what a client needs at hand: where the two seem to differ, the rule wins and this page is wrong.

The executor's loop as pseudocode, and the reference executors, are `ironflowx/ironflow`'s ([`docs/executors.md`](https://github.com/ironflowx/ironflow/blob/main/docs/executors.md)), as is the `ironflowx` binary that serves an engine (D85, D119). An app that runs its functions' code in the engine's own process copies a reference loop in Rust, [`examples/embed/src/executor.rs`](../examples/embed/src/executor.rs), which calls the same operations in process (D189).

## Scope

- **The schema.** Package `ironflowx.v1`, the `.proto` files in [`crates/ironflowx-proto/proto/ironflowx/v1/`](../crates/ironflowx-proto/proto/ironflowx/v1/). Generate the types from them; each field's comment there says its range and what its absence means. JSON field names are the proto's snake_case names, and a `json_text` field is a string holding JSON text ([Proto](architecture.md#proto)).
- **Values.** JSON text counts in bytes as sent: a run's input is at most 524,288 bytes, a step's input and output are under [Steps](#steps), and a run's output under [Ending a run or an execution](#ending). A step timeout, a function's or a begin's, is 1 to 86,400 seconds; a run timeout and a sleep, 1 to 31,622,400 (366 days). A timeout of 0, or none sent, is none. The retry policy's defaults, for the fields a function's put leaves out, are 10 attempts, a first delay of 1 second and a longest delay of 300 seconds or the first delay if longer: a failure that is not final, and not of a `once` step, is retried while attempts are left, each delay double the one before up to the longest, give or take a tenth. A report's `retry_after_seconds` can raise a delay past the longest ([Failure and retries](architecture.md#failure-and-retries)).
- **The wire.** Connect over HTTP, JSON or binary; gRPC and gRPC-Web are served too ([Wire](architecture.md#wire)). The key goes in `Authorization: Bearer <key>` and nowhere else. A failure carries `ErrorInfo { kind, message, hint, reason }` as a detail ([this page's Errors](#errors)); branch on `kind`, then on `reason` where this page names one, never on `message` or `hint`, which are for people ([Errors](architecture.md#errors), [Refusal reasons](architecture.md#refusal-reasons)). The one exception is a drain from an engine of 0.7.0 or earlier, which names no reason and says it only in text ([Stop claiming on a drain](#ending)).
- **The version.** A client targets a foundation release. Each release only adds to the one before: what `ExecutionService` sends and answers keeps its shape, byte for byte, but for the optional fields a release lists (D163, D167), and every other field of the proto keeps its number, name and type (TMR-11, `ci/proto-fields.sh`). So a client written for a release from 0.4 on still decodes a later engine's answers, provided it skips fields it does not know, as binary Protobuf does and a JSON parser does only when told to (`ignore_unknown_fields` or its like); 0.4 itself changed answers a 0.3 client reads (Protocol changes, 0.4). What it does with a value a later release allows is its own: 0.5's event data may be other than JSON (Protocol changes, 0.5). No field of the wire carries the version: a client declares the release it targets, as "protocol 0.6", and an engine of that release or a later one serves it, from 0.4 on (D190). What each release added is under [Protocol changes](#protocol-changes).

## Calls and scopes

Every operation, the scope its key must hold ([Keys](architecture.md#keys)), and whether a client may send it again, unchanged, when its answer was lost: the connection dropped, the call timed out, or what came back was not the engine's answer (rule 2 of [Wire](architecture.md#wire)).

| Service | Operation | Scope | Send again after a lost answer |
|---|---|---|---|
| `IdentityService` | `Whoami` | Any valid key | Yes: a read |
| `EnvironmentService` | `ListEnvironments` | `read` | Yes: a read |
| `EventService` | `Emit` | `write` | Only with the same `idempotency_key`; without one, check first ([Idempotency](#idempotency)) |
| `EventService` | `EmitBatch` | `write` | Only when every item has an `idempotency_key`, sent again with the same keys; else check first |
| `EventService` | `GetEvent`, `ListEvents` | `read` | Yes: reads |
| `KeyService` | `CreateKey` | `admin` | No: list the keys first, and again after the engine reopens, since it may have stored one whose secret is lost; revoke the one no holder has. With a `label` and `if_label_absent`, a repeat that still passes the caller's and the request's checks is `Conflict` while an unrevoked key with no recorded expiry holds the label ([Keys](architecture.md#keys), D135) |
| `KeyService` | `ListKeys` | `admin` | Yes: a read |
| `KeyService` | `RevokeKey` | `admin` | Yes: revoking a revoked key succeeds, but a key that revoked itself is refused |
| `FunctionService` | `PutFunction` | `write` | Only if this definition should still replace the current one: another put may have landed since. An identical put answers `changed: false` |
| `FunctionService` | `GetFunction`, `ListFunctions` | `read` | Yes: reads |
| `RunService` | `StartRun` | `write` | Only with the same `idempotency_key`; without one, a repeat starts a second run |
| `RunService` | `ForkRun` | `write` | Only with the same `idempotency_key`, and only where both attempts reach an engine that takes fork keys ([Forking a run](architecture.md#fork-keys)); without one, a repeat forks again |
| `RunService` | `RelabelRun` | `write` | Only once the run is read: the relabel may have landed, and the run moved again since. A live run already on the label answers `changed: false` |
| `RunService` | `GetRun`, `ListRuns`, `GetRunJournal`, `ExplainRun` | `read` | Yes: reads |
| `ExecutionService` | `ClaimRun` | `execute` | Not as a resend: sent again, it is a new claim. While the run the lost answer took stays `running` under that claim, a claim that names its pair may take it once its lease lapses, counting one [lost lease](architecture.md#execution-rules); the tenth in a row fails the run instead |
| `ExecutionService` | `BeginStep`, `CompleteStep`, `FailStep`, `CompleteRun`, `FailRun` | `execute` | Yes, with the same lease and the same request: it repeats no work, and answers what the first one did or what has happened since |
| `ExecutionService` | `Heartbeat` | `execute` | Yes: it renews again each lease whose run is still `running` under it, and answers `Conflict` for one whose execution is over |
| `ExecutionService` | `ReleaseRun` | `execute` | Yes: it answers the same `due_at` until the run is claimed again or ends, and `Conflict` after |

An executor's key needs `execute`, and nothing else for the loop ([Keys](architecture.md#keys)); one that forwards partial output also needs `read`, to check the fence first ([Partial output](#partial-output)).

<a id="errors"></a>

## Errors

A refusal carries the engine's `ErrorInfo` as a detail of type `ironflowx.v1.ErrorInfo`: every refusal of the engine does, on every protocol ([Wire](architecture.md#wire)). Over Connect it is a status other than 200 with Connect's error object, `{"code", "message", "details"}`; over gRPC and gRPC-Web, a 200 whose trailers carry `grpc-status` and the detail. A refusal inside an answer, a `Heartbeat` item's or an `EmitBatch` item's `error`, is an `ErrorInfo` alone. Each kind has one Connect code, and over Connect one HTTP status:

| Kind | `ErrorInfo.kind` | Connect code | HTTP status |
|---|---|---|---|
| `Invalid` | `invalid` | `invalid_argument` | 400 |
| `NotFound` | `not_found` | `not_found` | 404 |
| `Unknown` | `unknown` | `unknown` | 500 |
| `Unavailable` | `unavailable` | `unavailable` | 503 |
| `Unauthenticated` | `unauthenticated` | `unauthenticated` | 401 |
| `PermissionDenied` | `permission_denied` | `permission_denied` | 403 |
| `ResourceExhausted` | `resource_exhausted` | `resource_exhausted` | 429 |
| `Internal` | `internal` | `internal` | 500 |
| `Conflict` | `conflict` | `failed_precondition` | 400 |

- **Branch on `ErrorInfo.kind`** (D193), not on the status: kinds that ask for different handling share one, `Invalid` and `Conflict` 400, `Unknown` and `Internal` 500.
- **A kind the table does not name**, from a later engine, is handled as a lost answer ([`#lost-answer`](#lost-answer)), as `Client` handles it: it takes only an `ErrorInfo` of a kind it knows ([Wire](architecture.md#wire), rule 1). A release that adds a kind lists it under [Protocol changes](#protocol-changes).
- **An answer without `ErrorInfo` is not the engine's**, but for these refusals of Connect's library, made before the engine reads the request, with no detail:

| Connect code | When | Handle as |
|---|---|---|
| `invalid_argument` or `out_of_range`, 400 | The request does not decode, or its Connect headers are not ones the library takes | `Invalid` |
| `resource_exhausted`, 429 | A message over 16 MiB | `ResourceExhausted` |
| `unimplemented`, under 501 or 404 | The server does not have what the request asks for: a compressed request, which the engine never takes, or, from a server whose fallback answers so, a method | `Internal`: do not send it again |

Anything else without `ErrorInfo` is a lost answer, a proxy's or the library's ([Wire](architecture.md#wire), rules 2 and 4): a proxy's 502; a bare 401, 403, 404 or 503; a `failed_precondition` without `ErrorInfo`; a code under another status than its own; or, over Connect, a success other than a 200 of the type the request was sent in. The engine's door answers a method it does not have with a bare 404, so an engine older than the client shows as a lost answer there, not as `unimplemented`.

## The executor's loop

An executor claims a run, asks the engine about each step its code reaches, does the work only when the engine says to, and reports the outcome. The engine holds the run's history, so the executor keeps no state between calls: a new execution of the same run gets each recorded outcome back instead of doing the work again ([Execution rules](architecture.md#execution-rules)).

<a id="claim"></a>

### Claim

- **Name the pairs it runs.** `ClaimRun` names 1–100 different `name@code` pairs: each function the executor serves, with the code label of the code it holds for it. A run is claimed only under its own label, so an executor serves only the labels whose code it runs, and new code gets a new label (RUN-7, D88). A run started under `v2` is never claimed as `refund@v1`. To move a run to other code, an operator relabels it ([Relabel](architecture.md#relabel)).
- **Claim again when nothing came.** A claim waits up to `wait_seconds` (0–20, 20 when absent) and answers with no `claim` when nothing was due. Claim again; an idle claim appends nothing, so there is no need to back off.
- **Pick a lease length.** `lease_seconds` is 10–900, 60 when absent: long enough that the executor renews it in time ([Lease](#lease)).
- **Read the run's input from the claim.** A started run carries `input`; a run an event created carries `event`, the whole event, and no `input`; a fork carries what its source did. The code gets whichever is there.
- **Keep the lease.** Every later execution call about the run sends the claim's `lease` text, `<run-id>.<execution>`. One claim is one execution; it ends at the first answer below that says to stop.

<a id="steps"></a>

### Steps

- **Number steps from 1, in the order the code asks for them.** `position` is the executor's count of its `BeginStep` calls in this execution of the code: 1 for the first, one more for each, whether the answer was `run` or a recorded outcome. Each execution counts from 1 again, since the code runs from its start each time ([Steps](architecture.md#execution-rules)).
- **Make the code deterministic in its steps.** Each execution must ask for the same steps, by the same names, in the same order, until it reaches one with no outcome. A different name at a recorded position fails the run with `ironflowx.step_order` (RUN-4). A name is 1–256 bytes with no control character.
- **One step at a time.** Begin step `p + 1` only once step `p` has an outcome. A run has at most 1,000 steps.
- **Send the step's input at most 65,536 bytes**, JSON text, and its output at most 524,288 ([Values](architecture.md#execution-rules)). Only a step's first begin keeps its name, `once` and input.
- **Expect a step's work to run more than once.** A crash, a lost lease or a timeout between the work and its `CompleteStep` begins the step again in a later execution. Work outside the engine should be idempotent, keyed by the run ID and the step's position, which stay the same across executions and a relabel ([Relabel](architecture.md#relabel)). A fork is a new run, with its own run ID, so a forked step's work is done again under a new key, which is what a fork is for.
- **Mark a step `once` when it must not run twice.** No second execution begins a `once` step: one that an earlier execution began and left with no outcome fails with `ironflowx.unknown_outcome`, and the code sees that failure (RUN-5). `once` promises at most one attempt at the work, not that it finished. A failure reported for a `once` step is never retried (D93).
- **At a step's `timeout_at`, stop its work and report nothing** (D194). A `run` answer carries it when a step timeout applies; compare it with the executor's own clock. Send no `FailStep`, and no `ReleaseRun` unless the executor is stopping ([Ending](#ending)), which gives the run back with nothing counted: the engine fails the attempt with `ironflowx.step_timed_out` when it fires the timeout, which may come later than `timeout_at` ([Step timeouts](architecture.md#step-timeouts)), and a report it takes before that fire stands in its place. Keep renewing the lease until a call answers `Conflict`, then stop. No report follows, so a renewal refused otherwise is not left to the next one: handle it as any lease call refused so, by its row below, which for `Invalid` or `Internal` reports the body's failure with `FailRun`; send one whose answer is lost again, as any lease call, and give the run back once that has gone on for about a lease's length. The engine alone decides when the step timed out: a fast clock only ends the work early, and behind a slow one a renewal's `Conflict` ends it. Renewing more often than `renew_after_seconds` only sees the fire sooner.
- **A sleep is a step.** `BeginStep` with `sleep_seconds` or `sleep_until`, and no `once`, `input` or `timeout_seconds` ([Sleep](architecture.md#sleep)).
- **Complete the run with the number of positions reached.** `CompleteRun.steps` is how many positions this execution reached. Fewer than the run has begun fails the run with `ironflowx.step_order` (D110).

<a id="lease"></a>

### Lease

- **Renew every `renew_after_seconds`.** The claim answers it, a third of the lease's length. While the code works, send a `Heartbeat` naming the lease at least that often. Every accepted call that appends and keeps the execution running renews it too, so an executor that begins and completes steps quickly renews by working.
- **Renew only its own leases.** A heartbeat names 1–100 different leases and answers one result per lease, in their order. An executor that holds several runs may name their leases in one heartbeat, and reads each result on its own. It names only leases it holds.
- **Do not judge the lease by the clock.** A lease's deadline only makes the run claimable: a late call still works while no other claim has taken the run (D94), and a relabel or a fired timeout ends an execution before its deadline. The engine's answers say when to stop; `lease_until` against the executor's clock does not ([Lost leases](architecture.md#execution-rules)).
- **A restart gives every lease its whole length again** ([Opening](architecture.md#execution-rules)), so an engine that was down does not lose an executor's lease while it was down.

<a id="ending"></a>

### Ending a run or an execution

- **Complete the run** with `CompleteRun`, its output at most 524,288 bytes.
- **Fail the body** with `FailRun` and a `message` (1–8,192 bytes), an optional `code` (1–128 bytes, not starting `ironflowx.`), `final` and `retry_after_seconds` (0–86,400) ([Failure and retries](architecture.md#failure-and-retries)). The same fields report a step's failure with `FailStep`.
- **End the run with a step's recorded failure** with `FailRun` and `failed_step` alone: the step's position, whose failure is on record. The run then ends with that error exactly.
- **Give the run back** with `ReleaseRun` when the executor will not finish it, for example as it stops. The run is due at once and nothing is counted against it.
- **Stop claiming on a drain.** A claim that answers `Unavailable` with the reason `engine_stopping` means the engine is draining (`Engine::begin_drain`): every other call is still served. Claim no more; finish the runs held, or release them ([Waiting](architecture.md#execution-rules)). A door that has stopped serving refuses every call so, and a lease call refused so is sent again after a pause, as any `Unavailable`. An engine of 0.7.0 or earlier names no reason: there, a refusal whose message or hint is `the engine is stopping` says the same (D192).

<a id="obligations"></a>

## What to do with each answer

One row per answer an executor can get and per refusal it must handle. `ci/protocol-doc.sh` fails when an answer `ExecutionService` can give, or a `Conflict` or `Unavailable` reason of [Refusal reasons](architecture.md#refusal-reasons), or a refusal of either kind without a reason it knows, has no row here. "Stop" means: stop working on the run, report nothing more about it on this lease, and do not release it; the run is the engine's again. A resend of a call whose answer was lost is not "more".

| Call | Answer | Do |
|---|---|---|
| <a id="claim-empty"></a>`ClaimRun` | No `claim` | Claim again |
| <a id="claim-claim"></a>`ClaimRun` | `claim` | Run the code under its `lease` ([Claim](#claim)) |
| <a id="begin-run"></a>`BeginStep` | `run { attempt, timeout_at }` | Do the step's work, then report it with `CompleteStep` or `FailStep` at the same position. `attempt` is 1 plus the failures recorded for the step. If `timeout_at` passes before the work is done, stop the work, then report nothing and renew until `Conflict` ([Steps](#steps)) |
| <a id="begin-completed"></a>`BeginStep` | `completed { output }` | Do not do the work. The step's result is `output`, JSON text as it was recorded; go on to the next position. A sleep that has passed answers this with `null` |
| <a id="begin-failed"></a>`BeginStep` | `failed { error }` | Do not do the work. The code sees the step's recorded failure and decides: go on, or end the run with it (`FailRun` with `failed_step`). This is also how the code learns of a `once` step's unknown outcome and of a final step timeout |
| <a id="begin-ended"></a>`BeginStep` | `ended { run }` | Stop. The run has ended: completed, or failed by a step-order mismatch, too many steps, its run timeout, ten lost leases or another call. `run.status` and `run.error` say how |
| <a id="begin-sleeping"></a>`BeginStep` | `sleeping { due_at }` | Stop. The sleep ended this execution with nothing counted, and the run is queued until `due_at`; a claim then takes it, and the next execution's begin of the sleep answers `completed` ([Sleep](architecture.md#sleep)). Do not release it |
| <a id="begin-run-for-sleep"></a>`BeginStep` with a sleep | `run`, from an engine before 0.6, or at a position an earlier execution began as work, as one under another code label before a relabel | The engine ignored the sleep, or the position is a step to do. Do not treat the wait as done: fail the step with `final`, so the run stops where it can be seen (T14; the reference executors use the code `sleep_unsupported`) |
| <a id="complete-step-completed"></a>`CompleteStep` | `completed { output }` | Go on with `output`: the first output reported stands, which may not be this one (RUN-3) |
| <a id="complete-step-failed"></a>`CompleteStep` | `failed { error }` | A failure was recorded first. Go on as for `BeginStep`'s `failed` |
| <a id="fail-step-retry"></a>`FailStep` | `retry { due_at }` | Stop. The retry ended this execution, and the run is queued until `due_at` with the step still open; a later execution begins it again |
| <a id="fail-step-failed"></a>`FailStep` | `failed { error }` | The failure is the step's outcome: it was final, out of attempts or of a `once` step. The execution goes on; go on as for `BeginStep`'s `failed` |
| <a id="fail-step-completed"></a>`FailStep` | `completed { output }` | An output was recorded first. Go on with it |
| <a id="complete-run-ended"></a>`CompleteRun` | `ended { run }` | Done. Read `run.status`: a step-order mismatch fails the run here too |
| <a id="fail-run-retry"></a>`FailRun` | `retry { due_at }` | Stop. The body is retried in a later execution after `due_at` |
| <a id="fail-run-ended"></a>`FailRun` | `ended { run }` | Done |
| <a id="heartbeat-renewed"></a>`Heartbeat` item | `renewed { lease_until }` | Go on. Renew again after `renew_after_seconds` |
| <a id="heartbeat-error"></a>`Heartbeat` item | `error` | That lease's own refusal: handle it as the refusal below of the same kind, for that run alone |
| <a id="release-due-at"></a>`ReleaseRun` | `due_at` | Done with the run |
| <a id="conflict-lease"></a>Any call naming a lease | `Conflict` | Stop, at once. The execution was superseded by a later claim, another key holds the lease, or the execution is over: its run ended, was released, slept, was queued for a retry, was relabelled or timed out (D106, [The fence](architecture.md#execution-rules), [Step timeouts](architecture.md#step-timeouts)). These carry no reason: the kind alone says stop. Stop forwarding partial output too |
| <a id="not-found-lease"></a>Any call naming a lease | `NotFound`, `run not found` | The lease does not parse or names no run: the executor sent something it did not get from a claim. Stop |
| <a id="invalid"></a>Any call | `Invalid` | The request breaks a rule; the same request is refused the same way, so do not send it again unchanged. A step's output the rules refuse (`value_too_large`, `json_duplicate_key`, `json_nul`, `data_reserved_key`, `invalid_json`) is the code's failure: report it with `FailStep`, so that the run does not wait on a lease nobody renews. A sleep's `sleep_out_of_range` or `sleep_with_step_fields`, or a begin of step `p + 1` with `p` open, is the executor's own mistake. Any lease call refused so, those mistakes included, but a step's output or a `Heartbeat` while a step's work runs, which is left to the next renewal, leaves the run held: report the body's failure with `FailRun` (D193). Not final, as the reference loop in `examples/embed` sends it, the run is retried under its policy, and code that sends the same request again fails it once its attempts run out; `final` ends it now, as for a `CompleteRun` refused so, by its output, its `steps` or a step left open. A `FailRun` refused so is sent once more, final, with a message the rules take and no `code` ([Ending](#ending)), and if that is refused too, the run is given back with `ReleaseRun` and the executor stops claiming. Do not otherwise release it: a release counts nothing, so each later claim would meet the same refusal. Nor leave its lease to lapse: each lapse counts a lost lease, and the tenth fails the run with `ironflowx.executor_lost` ([Lost leases](architecture.md#execution-rules)) |
| <a id="unavailable-drain"></a>`ClaimRun` | `Unavailable`, `engine_stopping` | The engine is draining, or its door has stopped serving. Claim no more; finish or release the runs held ([Ending](#ending)). From an engine of 0.7.0 or earlier, with no reason: the message or the hint `the engine is stopping` |
| <a id="unavailable"></a>Any call | `Unavailable`, otherwise | Nothing ran, or a read went unanswered, or the engine is starting or its ledger failed. Send it again after a pause: every call an executor makes but a claim is safe to resend, and a claim simply claims again |
| <a id="lost-answer"></a>Any call | No answer, or `Unknown` | The call may have run. Send a lease call again, unchanged, with the same lease: it repeats no work. Do not resend a claim: claim again; [Calls and scopes](#calls-and-scopes) says when a claim may take the run the lost answer took. A `Heartbeat` may go out before the resend, or while it waits: a renewal changes nothing the resend answers (D193). The reference loop in `examples/embed` sends none, and gives up on a resend after about a lease's length. A heartbeat item answered `Conflict` then means the execution is over, whether the lost call ended it, by a retry, a sleep, a release or the run's end, or something else did: stop, as for any `Conflict` |
| <a id="unauthenticated"></a>Any call | `Unauthenticated` | The key is missing, malformed, revoked or expired. Stop claiming; nothing about the request will change it |
| <a id="permission-denied"></a>Any call | `PermissionDenied` | The key lacks the scope ([Calls and scopes](#calls-and-scopes)). Stop claiming |
| <a id="resource-exhausted"></a>Any execution call | `ResourceExhausted` | A message over 16 MiB, which the value limits above keep an executor from sending. Do not send it again |
| <a id="internal"></a>Any call | `Internal` | An engine fault, or, from `Client`, which adds the hint `the engine is older than this client`, an operation the engine does not have ([Errors](#errors)). Do not send it again. A lease call refused so, but a `Heartbeat` while a step's work runs, which is left to the next renewal, leaves the run held: report the body's failure with `FailRun`, as for `Invalid`; a `CompleteRun` or `FailRun` refused so has the run given back with `ReleaseRun`, and the executor stops claiming, since the next claim would likely meet the same fault. A release refused too leaves the run to the rule for one whose claim's answer was lost ([Calls and scopes](#calls-and-scopes)) |

A caller meets these refusals by reason:

| Call | Answer | Do |
|---|---|---|
| <a id="idempotency-key-other-function"></a>`StartRun`, `ForkRun` | `Conflict`, `idempotency_key_other_function` | The key already named a run of another function. Use another key ([Starting a run](architecture.md#starting-a-run)) |
| <a id="run-ended"></a>`RelabelRun` | `Conflict`, `run_ended` | The run has ended and cannot be relabelled. Fork it instead, while its journal has room for the fork's entry ([Relabel](architecture.md#relabel)) |
| <a id="run-held"></a>`RelabelRun` with `if_unheld` | `Conflict`, `run_held` | An execution holds the run. Wait, or relabel without `if_unheld` to take it from that execution on purpose |

<a id="idempotency"></a>

## Idempotency

- **Events.** An `Emit` with an `idempotency_key` (1–256 bytes, no NUL) stores one event for that key in the environment, for as long as the event exists: a repeat answers the first event's ID with `duplicate: true`. In `EmitBatch`, each item's key works so on its own. Without a key, a resend after a lost answer may store a second event, which triggers its functions' runs again ([Event rules](architecture.md#event-rules)).
- **Start keys.** `StartRun` and `ForkRun` share one key space of their own, beside the events' keys: a key names one run of one function for as long as the run lasts. A repeat whose request passes its own checks, a fork's source and recorded steps among them, answers that run with `duplicate: true`, whatever its input, `from_step` or `code`; a key that named a run of another function is `Conflict` ([Starting a run](architecture.md#starting-a-run), [Forking a run](architecture.md#fork-keys)).
- **Lease calls.** A call that names a lease, sent again with the same lease, repeats no work: a step's first outcome stands (RUN-3), and the answer follows the run's state then ([The fence](architecture.md#execution-rules)), which for an execution that is over can be `Conflict`. Once another claim has taken the run, every call that reaches the fence with that lease is `Conflict`, a heartbeat for that lease's item alone.
- **Work outside the engine.** Key it by the run ID and the step's position ([Steps](#steps)).

<a id="waiting-for-a-run"></a>

## Waiting for a run

A caller that shows a run, or waits for its end, does not poll `GetRun` (D186):

- **Send the length it last read.** `GetRun` with `seen_journal_length`, the run's `journal_length` from its last read, and `wait_seconds` (1–20). It answers once the length differs from the one sent, when the wait ends, or at a drain, always with the run. Compare the lengths to tell a change from the end of the wait, then read again with the new length.
- **Wait only with a length.** A wait without `seen_journal_length` is `Invalid`, reason `wait_without_seen_journal_length`. `wait_seconds` absent or 0 answers at once.
- **A refused key stops the wait.** A key revoked or expired while it waits gets the admission's refusal, not the run. A ledger fault answers `Unavailable`.
- **Pause after an early unchanged answer.** The same nonzero length before the wait's end means the engine is draining, and every later wait answers at once: wait a moment before reading again, as after an `Unavailable`.
- **A length of 0 means the engine cannot wait.** An engine before 0.7 ignores both fields and answers at once, with no `journal_length`. Every run has at least one entry, so read again after a pause instead of waiting from 0.

<a id="partial-output"></a>

## Partial output

An executor that shows a reader pieces of a step's output before it reports the outcome sends them itself; the engine neither records nor carries them (D184). Before it forwards a piece, or a batch of pieces, it reads `GetRun` and forwards only while the run is `running` and its `execution` is the executor's own, and stops forwarding at the first `Conflict` its lease meets. What a reader may take from a piece, and why comparing the lease deadline with the clock is no check, are in [Partial output](architecture.md#partial-output).

<a id="protocol-changes"></a>

## Protocol changes

What each release added to the protocol, from 0.4, the first with runs. From 0.4 on, no release changes a field's number, name or type, and none changes an answer but those it lists here, so a client ignores what it does not use (D163, D167, TMR-11). A refusal reason is `ErrorInfo.reason` ([Refusal reasons](architecture.md#refusal-reasons)); an explanation's reason is `Explanation.reason` ([Explain](architecture.md#explain)).

### 0.4

- **Functions, runs and executions** (D86, D87, D90): `FunctionService` (`PutFunction`, `GetFunction`, `ListFunctions`), `RunService` (`StartRun`, `GetRun`, `ListRuns`) and `ExecutionService` (`ClaimRun`, `BeginStep`, `CompleteStep`, `FailStep`, `CompleteRun`, `FailRun`, `Heartbeat`, `ReleaseRun`). `ExecutionService` as 0.4 shipped it is the base later releases add to (D163).
- **The `execute` scope** (D107), in `CreateKeyRequest.scopes`, `KeyInfo.scopes` and `WhoamiResponse.scopes`. A bootstrap, seed or recovered key holds it, so a 0.3 client, which refuses the scope, fails to decode its `Whoami` and any key page holding such a key.
- **An embedder's call** (D121): `WhoamiResponse.key_id` is optional, absent for an embedder's call, which no door carries. One answer changes: `KeyInfo.created_by` is `embedder:<name>` for a key an embedder created, and a 0.3 client fails to decode a page holding one.
- **`Conflict`** (D106), `failed_precondition` on the wire, always with `ErrorInfo`.

### 0.5

- **Refusal reasons** (D134): `ErrorInfo.reason` (field 4), with the first reasons: `name_required`, `name_too_long`, `name_empty_segment`, `name_invalid_character`, `name_reserved`, `data_too_large`, `metadata_too_large`, `metadata_not_object`, `version_out_of_range`, `invalid_idempotency_key`, `value_too_large`, `json_duplicate_key`, `json_nul`, `data_reserved_key`, `invalid_json`, `batch_too_many_items` and `batch_too_large`.
- **Event data with a content type** (D138): `EmitRequest.content_type` (6), so each of `EmitBatch`'s items too, and `Event.content_type` (9). An event emitted with `text/event-stream` carries that text in `Event.data`, so a 0.4 client that parses `data` as JSON fails when that text is not valid JSON, in `GetEvent`, `ListEvents` and a claim's `event` alike; reasons `content_type_unknown`, `data_not_utf8` and `data_nul`.
- **Find events** (D131): `GetEventRequest.idempotency_key` (2), with `event_id` now optional, exactly one of the two; `ListEventsRequest.name` (3).
- **Keys by label** (D135): `CreateKeyRequest.if_label_absent` (4), with which a create that passes its other checks is `Conflict` while a key holds the label ([Keys](architecture.md#keys)); `ListKeysRequest.label` (3).
- **Runs by label** (D139): `ListRunsRequest.code` (6).
- **The journal** (D140, D159): `GetRunJournal`, by `position` (2), `limit` (3) and `cursor` (4), answering `next` (2); `JournalEntry` and its kinds' messages; reason `position_out_of_range`.
- **Fork** (D144–D149, D160): `ForkRun`, by `run_id` (1), `from_step` (2), an optional `code` (3) and `idempotency_key` (4), answering `duplicate` (2) when the key already started or forked a run of the same function, after the request's checks, `Run.forked_from` (19), `ForkSource`, the journal's `forked` entry, with `ForkTarget` on the source's side, and `carried` entries; reasons `from_step_out_of_range`, `steps_not_recorded` and `idempotency_key_other_function`.
- **Relabel** (D150–D153): `RelabelRun`, with `if_unheld`, answering `run` (1) and `changed` (2), false for a live run already on the label, and the journal's `relabelled` entry; reasons `run_ended` and `run_held`. One answer changes: `ReleaseRun` from an execution a relabel ended is `Conflict` (D151).
- **Explain** (D154–D158, D161): `ExplainRun`, `Explanation` and `Next`, with the reasons `waiting_for_claim`, `retry_delay`, `leased`, `lease_lapsed`, `completed` and `failed`, and a fork's `forked_from` (22).

No execution request or answer changed shape but by two fields executors read: `Event.content_type`, in a claim's `event`, and `ErrorInfo.reason`, in a refusal and in a heartbeat item's `error` (D151, D163).

### 0.6

`ExecutionService`'s additions are D167's list, completed by D172 and D174.

- **Sleep** (D166, D167, D172): `BeginStepRequest.sleep_seconds` (6) and `sleep_until` (7), in the oneof `sleep`, and the answer `BeginStepResponse.sleeping` (5), a `Sleeping { due_at }`. The execution the sleep ended fares as a released one while the run stays queued: its `ReleaseRun` answers the sleep's `due_at` and appends nothing, and its next `BeginStep` is `Conflict` ([Sleep](architecture.md#sleep)); reasons `sleep_out_of_range` and `sleep_with_step_fields`. The journal's `step_began` gains `sleep_until` (6); explain gains the reason `sleeping` and `queued_because: slept` (D168).
- **Run timeout** (D170, D177): `PutFunctionRequest.run_timeout_seconds` (7) and `Function.run_timeout_seconds` (9); `Run.deadline` (20), `Explanation.deadline` (24), and `deadline` on the journal's `created` (5) and `forked` (8) entries. A run that times out fails with the error code `ironflowx.run_timed_out` (D171).
- **Step timeout** (D174–D176, D178): `PutFunctionRequest.step_timeout_seconds` (8), `Function.step_timeout_seconds` (10) and `BeginStepRequest.timeout_seconds` (8); the answer `StepRun.timeout_at` (2); `Run.step_deadline` (21), `Explanation.step_deadline` (23) and the journal's `step_began.deadline` (7). A timed-out step fails its attempt with the error code `ironflowx.step_timed_out`, a final timeout recording it as the step's failure, and while the run stays queued, before its next claim, the timed-out execution's calls, and its lease's item in a `Heartbeat`, answer `Conflict`, `this execution timed out`, but `CompleteStep` and `FailStep` of a step whose outcome is recorded, which answer it ([Step timeouts](architecture.md#step-timeouts), D176, D178).

### 0.7

- **Waiting for a run** (D186): `GetRunRequest.seen_journal_length` (2) and `wait_seconds` (3), and `Run.journal_length` (22); reason `wait_without_seen_journal_length`.
- **Room for a run to end** (D188): a call that would number a journal entry past `u32::MAX`, or a call naming a live run, and leaving it live, that would number one into the engine's reserve ([The journal](architecture.md#the-journal)), is `Invalid`, `journal numbers are used up`.

### 0.7.1

- **A drain says so by reason** (D192): reason `engine_stopping`, `Unavailable`, on a claim once the engine drains and on any call once a door has stopped serving. The message and hint are as before, so a client that matched them still works; one written from this page branches on the reason.
