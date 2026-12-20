# Ironflow X foundation

The crates any Ironflow X product links. They commit one environment's events durably, in order, and read them back.

## Language

### Tenancy

**Environment**:
The unit of isolation: one ledger, one directory, one stream of events.

**Incarnation token**:
A random value minted with an environment. An environment recreated under the same ID would get a new one, so the old directory, its records and its cursors are refused; no call recreates one yet.

**Environment reference** (`EnvRef`):
An environment's ID with its incarnation token. A ledger is opened with one, and work is never looked up by the ID alone.
_Avoid_: Environment ID, where the reference (ID and token) is meant

**Tenant**:
The top isolation boundary, and the quota boundary once there are quotas. One default tenant on a single node, hidden from keys and addresses.

**Project**:
A group of environments inside a tenant.

**Address**:
A path derived for people and agents: `project/environment` on a single node, `tenant/project/environment` once tenants show.

**Key**:
A credential bound to one environment, holding a set of scopes.

**Key label**:
Optional text that helps an administrator identify a key. A guarded create can require the label to be free.

**Admin key**:
Any key holding the `admin` scope.

**Bootstrap key**:
The admin key bootstrap makes, holding all four scopes: the seed if one is given, else a minted key.

**Seed**:
A key the host supplies: bootstrap uses it instead of minting one, and an open after it can rotate to it.

**Recovered key**:
The admin key a host makes from the data directory alone, when no admin key's secret is left.

**Scope**:
What a key may do: `read`, `write`, `admin`, `execute`. A set, not a ladder.

**Emitter**:
Who made a change, as stored on every event: `key:<key-id>`, or `embedder:<name>` for an embedder that calls the ledger without keys, or the engine with its own call. A created key's `created_by` names its creator too, but writes a key as its bare key ID, in `control.db` and on the wire.

**Grant**:
What a verified key may do: its ID, scopes, environment and expiry. Never stored.

**Data directory**:
The directory a host opens an engine on: the engine's root, with its control plane and ledgers.

**Engine**:
What a host opens on a data directory: it owns the control plane and the environment's ledger, and admits every call.
_Avoid_: operation layer

**Control plane**:
The record of which tenants, projects, environments and keys exist, in `control.db`.

**Bootstrap**:
Creating the default tenant, project, environment and first admin key, once.

**Unsettled commit**:
A control-plane commit that SQLite failed after writing it to the WAL. No open connection sees it, but the next open of `control.db` may find it landed, unless a later write or the last close clears it.
_Avoid_: Unknown (that is a ledger append's lost outcome, which closes the ledger)

### Storage

**Ledger**:
One environment's commit log, read store and the single writer between them.

**Cell**:
One fenceable volume, written by one node, holding many ledgers: the unit of ownership. Not built yet: the `ironflowx-cell` crate is named for it and implements the ledger.

**Submission**:
One call to the ledger's `submit`: of events, a single emit or a batch; of execution rules, one command. It commits at most one record, and none when nothing changes: every item a duplicate or refused, or a command that only answers.

**Writer**:
The one thread that takes each submission in turn: decides it, appends its record, acknowledges, then folds.

**Read store**:
`read.db`, the SQLite tables the fold builds from the commit log. Derived state: rebuilt from the log, never trusted over it.

**Fold**:
Writing one record's entries, its record ID and the new applied position to the read store, in one transaction.

**Sealed log**:
A commit log that takes no more appends, as a lossy repair leaves it. It still opens; its first append fails the ledger.

**Ledger fault**:
An open ledger becoming `Unavailable`, whatever made it fail. It stays so until it is reopened. Closing a ledger is not one.

**Record**:
One unit of a ledger's commit log, holding everything one submission commits: its envelope, then its ordered entries.
_Avoid_: Log record (that is the segment log's own type)

**Envelope**:
The head of every record after the genesis record: format version, incarnation token, record ID, attribution and event-clock time.

**Entry**:
One change inside a record, of one kind: an event, or one of execution rules' (among them a function put, a run created, a claim, a lease renewed or lost, a run released, a step begun, completed or failed, a run completed or failed, and from 0.6 the companions of a put, a creation or a fork, and a begin: a function's timeouts, a run's deadline, a step's deadline and a scheduled sleep). A record's entries are ordered.

**Record ID**:
A record's own UUIDv7, drawn by the writer at the append and copied by replay. A copy of a directory keeps the IDs of the records it copied, and what each copy appends next has its own. `read.db` keeps the last applied record's, and open compares it with the log's record at that position.

**Genesis record**:
The first record of a ledger's log, carrying the ledger's identity: format version, environment ID and incarnation token.

**Position**:
A record's place in the commit log, counted from 0.
_Avoid_: Log offset (that is the segment log's own term)

**Committed head**:
One past the last fsynced record: the segment log's watermark.

**Applied position**:
One past the last record the fold has written to the read store.

**Log record**, **log offset**:
The segment log library's own record and offset. They stay inside the ledger and never appear in its interface.

### Events

**Event sequence**:
An event's place in commit order, counted from 1. Each event has one, so a record that holds a batch holds several.

**Event clock**:
What a ledger's writer stamps records with: the clock the ledger was opened with, held from going back. It stamps every record after the genesis record.

**Content type**:
What an event's data is. Absent means JSON; otherwise the data is stored and returned as sent, and nothing reads inside it.

**Idempotency key**:
An optional client value on an emit. A second emit with a key already used in the environment returns the original event's ID, marked a duplicate, instead of storing another. The same key can read the original event in that environment.

**Run ID** (`RunId`):
A run's identity: an opaque UUIDv7, as an event ID is, drawn by the writer.

**Engine event**:
An event the engine appends itself, under a name it owns: `ironflowx.run.completed` or `ironflowx.run.failed`. No client can emit one.
_Avoid_: system event

**Hint**:
What a refusal says the caller can do about it, beside its kind and message (`OpError::hint`, `Refusal::hint`). Optional.

**Refusal reason**:
An optional stable code identifying the rule that refused a request or item (`OpError::reason`, `Refusal::reason`). The kind still determines retryability. See [Refusal reasons](docs/architecture.md#refusal-reasons) (D134).

**Size limit**:
The most a caller may send: the bytes of an event's name, data, metadata and idempotency key, a batch's events and their data and metadata together, a key's label, an embedder's name; and a message on the wire. Each is a constant in `ironflowx_core::limits`. **Checking an emit** (`check_emit`) runs event rules' checks of one emit without submitting it, so a payload is sized before it is sent.

### Runs

**Function**:
A named definition: a code label, the events that trigger it, and a retry policy. The engine never holds its code.

**Code label**:
Text the builder chooses to name one version of a function's code (`v1`, a commit hash). A run keeps the label it was created with until a relabel. `ListRuns` with `code` lists the runs on a label.

**Trigger**:
An exact event name a function lists; at most 10 per function, and at most 20 functions per name. A put that leaves a name out frees its place. Each new event an emit stores creates one run of each function its name triggers then, in the event's own record; an idempotent repeat and an engine event create none.

**Retry policy**:
A function's `max_attempts`, `first_delay_seconds` and `max_delay_seconds`, each held only if it was put; a default is applied when the policy is used.

**Run timeout**:
A function's `run_timeout_seconds`: how long a run of it may take from its creation before the engine fails it with `ironflowx.run_timed_out`.

**Step timeout**:
A function's `step_timeout_seconds`, a default, or a begin's `timeout_seconds`, the lower of the two when both are set: how long the execution that begins a step may take over it before the engine fails that attempt with `ironflowx.step_timed_out`: retried while attempts remain, else, or for a `once` step, the step's final failure.

**Deadline** (of a step):
The begin record's event time plus the step timeout that applied, set by each begin that has one and given to the executor as `timeout_at`. It belongs to the execution that began the step and stops counting when that execution ends.

**Effective deadline**:
When a deadline may fire: a run's is its deadline; a step's is the later of its deadline and the open's time plus its execution's lease length, the claim's own rule, so a restart does not time out work that is still alive.

**Timed out** (an execution):
The execution a step timeout ended. The run's `timed_out` mark says so until the next claim clears it, and while the run stays queued that execution's calls answer `Conflict`, `this execution timed out`, but a report of a step recorded earlier, or of the step a final timeout failed, which answers that step's outcome.

**Deadline** (of a run):
Its creation record's event time plus its function's run timeout, fixed when the run is made: a put, a relabel or a reopen does not move it. A fork, a new run, gets a fresh one from its function's run timeout then. The engine fails a run that has not ended once its deadline has passed, whether or not anyone asks: a deadline is fired, a due time is checked.
_Avoid_: due time, which only makes a queued run claimable

**Fire**:
`Engine::fire_due`: one submission, as the engine, that fails the runs whose deadline has passed, and the attempts of the steps whose effective deadline has, at most its limit of runs (1 to 500), earliest effective deadline first, then run ID, and answers how many and the next effective deadline left. It leaves out a timeout whose run's journal has no room for it (D188). A batch that is not full leaves none due; after a full one, the next fire takes the next batch. Not an operation.
_Avoid_: timer, tick

**Timer driver**:
`Engine::drive_timers`: the engine's one background task, which fires each deadline a fire can take once it has passed, waking at the next deadline, at a commit and at least every 5 seconds, and submitting only when one has passed. `ironflowx-host`'s `serve` runs it and a drain ends it; an engine nobody drives gets no timeouts, while sleeps and retry delays still work.
_Avoid_: scheduler, sweeper

**Run**:
One durable invocation of a function, created by an event, started directly, or forked from another run. Its status is `queued`, `running`, `completed` or `failed`, and changes only when a record commits.

**Origin** (of a run):
What created it: an event, which the run names by ID and its claim carries whole, or a direct start, whose input it holds.

**Fork**:
A new run of the source's function with the same input or event ID. Its `forked_from` names the source run and the step from which work can begin again. A fork may carry a start key, so a retried fork answers the run the first one made.

**Source** (of a fork):
The run a fork was made from, which `forked_from` names. A fork never changes it but for one `forked` entry in its journal.

**Carried step**:
A step before the fork point. It names its origin, the run that first recorded its outcome. An executor receives that outcome when it asks for the step by its recorded name.

**Origin** (of a carried step):
The run in which a carried step's outcome was first recorded. A fork of a fork names the origin, not the fork between, and reads the outcome there.
_Avoid_: the origin of a run, which is what created it

**Start key**:
A direct start's or a fork's idempotency key. Start keys are a space of their own, beside events' keys, shared by starts and forks, and each names one run of one function for as long as the run lasts: a start or a fork again with it, once its request passes the checks that come before the key, answers that run as a duplicate if it is of that function, and is a conflict (`idempotency_key_other_function`) if it is of another.

**Run summary**:
A run as `ListRuns` shows it, without the fields that row of [Execution rules](docs/architecture.md#execution-rules) lists: its input and its output among them.

**Executor**:
Any program that claims runs and performs their code, with a key that holds `execute`.

**Execution**:
One executor's turn at a run, from its claim until it ends, is released, sleeps, times out, is superseded or its run is relabelled; numbered from 1 per run.

**Lease**:
An execution's hold on its run, with a deadline after which another claim may take the run; its text is `<run-id>.<execution>`, and every execution call after the claim sends it. An accepted call that appends and keeps the execution running renews it.

**Open time**:
The event time a ledger notes when it opens, the later of its clock and the last record, and keeps in memory only. A claim takes a `running` run only once its lease's deadline, and the open time plus the lease's length, have both been reached, so an open lapses no lease. It is no record's time.

**Lost lease**:
A lease whose deadline passed and whose run another claim then took. The tenth in a row without progress fails the run instead, with `ironflowx.executor_lost`; [Lost leases](docs/architecture.md#execution-rules) says what sets the count back to 0.

**Heartbeat**:
A call that renews the leases it names, each answered on its own, in one record.

**Journal**, **journal entry**:
A run's journal is the entries about it, in commit order, numbered from 1 with no gap: its creation, each claim, release and relabel, each step's begin, output and failure, a failure outside any step, and its end. Each entry has the time of its record and who made it. A lease renewal is not an entry. `GetRunJournal` reads it, and replaying it gives the run but for its lease deadline.
_Avoid_: History, audit log, where the journal is meant

**Journal page**:
What one `GetRunJournal` answers: up to its limit of entries, oldest first, stopping before 3 MiB of payload, and a cursor to the next page unless it is the last. With a position, only that step's entries.

**Journal length**:
The number of a run's last journal entry. Every entry raises it and nothing else does, so it tells a reader that a run changed without saying how.
_Avoid_: version, revision

**Release**:
An executor's giving its run back: the run is due now, and nothing is counted against it.

**Relabel**:
Changing the code label of a run that has not ended (`RelabelRun`). The run keeps its ID, steps and attempt counts, and its lost leases in a row go to 0. A `running` run is queued due now, and its execution is over: its calls fare as a released one's, but its `ReleaseRun` is `Conflict`. A `queued` run, a sleeping one included, keeps its due time. With `if_unheld`, refused while an execution holds the run.

**Superseded**:
Of an execution: a later claim took its run, so each of its calls is refused `Conflict`.

**Fence**:
The checks every call that names a lease meets, in the decision that writes: the run exists, the execution is its current one, and the key is the one that claimed it.

**Waiting claim**:
A claim that found no due run and waits, up to `wait_seconds`, for a commit, a due time or 5 s, then reads again; it submits only once a run is due, so it appends nothing while it waits.

**Waiting read**:
A `GetRun` that names the journal length its caller last saw and waits, up to `wait_seconds`, for the run's to differ, reading again at each commit and on no tick; it answers the run as it is when the length differs, the wait ends or the engine drains, never `Unavailable` for a drain, and a waiting read sent after the drain began reads once and answers. It appends nothing, and the engine keeps no record of who waits on which run.
_Avoid_: watch, subscription, long poll

**Drain** (of claims):
`Engine::begin_drain`, which the host calls first as it stops. A new claim admitted after the drain began answers `Unavailable` with no read. A waiting claim samples the drain before reading and considers any claimable run first. If none is claimable, a sample that saw the drain ends the wait with `Unavailable`. A drain that starts after the sample can cause another read. A claim returns any run the writer gives it. If the writer gives it no run, it continues the wait checks with the same pre-read sample. At the drain check, a drain already sampled ends the claim as `Unavailable`. A drain first seen after the sample causes another read. Every claim it ends is `Unavailable` with the reason `engine_stopping` (D192).

**Step**:
A named unit of work inside a run whose outcome is recorded once. Its place in the run, from 1, with its name, is its identity; that place is not a record's position.

**Recorded outcome**:
A step's output, or its final failure, which never changes; asking about the step again returns it, an output byte for byte. The first outcome stands.

**Partial output**, **piece**:
What an execution shows of a step's output before it reports the outcome, piece by piece. The engine neither records nor carries it, and it is never an outcome: the recorded outcome replaces whatever was shown, a reader may have seen pieces from an execution later superseded, and a crash loses them.
_Avoid_: Stream, progress

**Once** (step):
A step no second execution of its run begins. One an earlier execution began and left open fails with `ironflowx.unknown_outcome` instead of running again.

**Attempt**:
A try at a step or the body that ends in a reported outcome, or for a step in a step timeout, retried or final. Failed attempts count against the current retry policy separately for each step and for the body. Losing or releasing a lease spends no attempt.

**Body**:
The function's code outside any step. Its failures have their own count.

**Retry**:
A queued run due after the recorded delay, with the execution that reported the failure over. The next executor starts from the top and replays recorded step outcomes.

**Due time**:
When a queued run may be claimed: now for a new or released run, or one a relabel took from its execution, later for a retry or a sleep; a relabel of a queued run keeps its due time. A claim checks it, and nothing fires for it.
_Avoid_: deadline, which ends something whether or not anyone asks

**Sleep**:
A step that waits: `BeginStep` with `sleep_seconds` (1 s to 366 days), or with `sleep_until` up to 366 days ahead, answers `sleeping { due_at }`, queues the run, due then, with no lease, and ends the execution with nothing counted. The execution that claims it once due finds the sleep completed, with output `null`. Its due time is set at its first begin. A `sleep_until` that has passed completes the step at once, with `null`.
_Avoid_: delay, timer, where a sleep is meant

**Step order**:
The names a run's code asks for, position by position. Asking for another name at a recorded position, or completing short of the steps begun, fails the run with `ironflowx.step_order`.

**Replay**:
Running a function's code again from the top, where each step with a recorded outcome returns it instead of doing the work.

**Explanation**:
The engine's answer to "why is this run where it is" (`ExplainRun`): one reason, the facts behind it, and the nexts that would move the run. It reads committed state, the event time and the open time, and appends nothing.

**Reason** (of an explanation):
Which of seven situations a run is in: `waiting_for_claim`, `retry_delay`, `sleeping`, `leased`, `lease_lapsed`, `completed` or `failed`, decided by its status and the claim rule's own predicate. The set is open: a later release may add one.
_Avoid_: refusal reason, which says why a call was refused

**Next** (of an explanation):
An operation that would move the run, ready to send: its whole request as JSON text, the scope it needs and its effect in one sentence. A relabel's always sets `if_unheld`. A failed run's is a fork from the first step its error makes untrustworthy.

**Leased on label** (`leased_on_label`):
How many runs of the same function and code label an execution holds at that moment. It counts leases, not executors: zero means most likely no executor serves the label.

**Queued because** (`queued_because`):
The last thing that left a waiting run queued: `created`, `forked`, `released`, `retried`, `relabelled` or `slept` (a sleep's `released`, once its due time has come), the latest such entry of its journal.

### Packaging

**Foundation**:
The reusable library crates any Ironflow X product links. The crates and facade share a release
version (D125).

**Facade**:
The `ironflowx` crate: an app's one dependency on foundation, holding what an app uses and none of the engine's own parts.

**Proto**:
The `.proto` files of `ironflowx.v1`, the one definition of the wire: each operation's request and answer, and the error a call fails with.

**Operation table**:
The service-grouped rows that `ironflowx-proto`'s `for_each_operation!` supplies to a callback.
Each names the operation, its domain and wire request and answer, its scope and whether it
changes state. `Operation`, the HTTP door handlers, host `Logged` and the test adapters
expand from it (D136). `Engine`, `Client`, the `Operations` trait and the domain types are
hand-written (D53).

**Proto client**:
`Operations` over the network: a caller that reaches an engine through a door. "A client" stays any caller.
_Avoid_: Remote client

**Door**:
A transport adapter for calls from outside the engine's process.

**HTTP door**:
The first door: turns Connect, gRPC and gRPC-Web calls into `Operations` calls and back.

**Embedder**:
An app that links foundation. One that calls the ledger directly, without keys, is trusted by it, the attribution it supplies included.

**Embedder's call**:
The call an embedder makes to its engine as itself, with no key (`Engine::embedder_call`): admitted as admin by any engine of its environment and incarnation, a copy of its directory included, as a key is, attributed `embedder:<name>`, never revoked or expired, and carried by no door (D121).

**The engine's maker**:
`embedder:engine`, the attribution of what the engine writes when no request asks it to (`SubmitAs::engine()`): only `ironflowx-operations` may build it, and no embedder may take the name (D165).

**Host**:
An embedder that opens an engine on a data directory and serves it through a door. The first is the `ironflowx` binary, built in `ironflowx/ironflow`, not here (D85).

### Testing

**Lost reply**:
An answer the caller does not receive after the engine has answered. In RUN-13's door tests a
proxy receives the original answer and drops it, so a replay can be compared with that answer.

**Execution model**:
A test's reference state for a seeded history of execution commands, forks and relabels among them,
and from 0.6 sleeps, run and step timeouts, fires and reopens. It predicts replies, recorded changes
and each run's explanation, and checks every run after each command, then the run queries and
journals again after the read store is rebuilt (D123, D162, D181).

**Fault point**:
A named place in the commit, recovery, bootstrap, seed or key-change path, such as after fsync and before the acknowledgment, where the crash test stops the process, or another test fails the writer (`__fault-points`).
_Avoid_: Kill point

**App ref**:
The `ironflowx/ironflow` branch that foundation's `conformance` job builds and runs against a change that is not only `docs/` and Markdown: the one line of `ci/app-ref`, `main` unless a change the app must follow names the app's matching branch (D122).

**App pair**:
A foundation PR and an `ironflowx/ironflow` branch that land together because the app must follow the change (D122).
_Avoid_: Paired ticket
