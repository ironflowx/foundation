# Behaviors

What a client observes. Invariants that no single example can show are in [`../invariants.md`](../invariants.md); the rules these scenarios sample are in [`../architecture.md`](../architecture.md).

## Files

| File | Scenarios | IDs |
|---|---|---|
| [`events.feature`](events.feature) | 49 | Emit EVT-001–009 · gates EVT-010–017, EVT-038–039 · content type EVT-070–072 · lookup by key and by name EVT-073–077 · batch EVT-020–025 · idempotency EVT-030–037 · reading EVT-040–055 · read your writes EVT-060–062 |
| [`tenancy.feature`](tenancy.feature) | 40 | Bootstrap and open ACC-001–018 · authentication ACC-020–024 · scopes ACC-030–032 · creating and listing keys ACC-040–047 · revoking and expiry ACC-050–054 · who emitted ACC-060–061 |
| [`functions.feature`](functions.feature) | 19 | Definitions FUN-001–008 · triggers FUN-010–014 · starting a run FUN-020–025 |
| [`execution.feature`](execution.feature) | 51 | Claiming EXE-001–008 · steps and replay EXE-010–019 · failure and retries EXE-020–028 · leases and the fence EXE-030–039 · the end of a run EXE-040–047 · reading runs EXE-050–051 · restarts and clocks EXE-052–054 · engine events by name EXE-055 |
| [`journal.feature`](journal.feature) | 25 | What a journal holds JRN-001–009 · reading it JRN-010–017 · waiting for a run to change JRN-018–023 |
| [`fork.feature`](fork.feature) | 21 | Fork creation, replay, attribution and refusal FRK-001–021 |
| [`relabel.feature`](relabel.feature) | 14 | Relabel FRK-030–043, numbered with the fork's |
| [`explain.feature`](explain.feature) | 25 | Why a run waits XPL-001–007, XPL-017, XPL-018, XPL-021 · a failed run XPL-008–012, XPL-019, XPL-020 · every explanation XPL-013–016; XPL-013 and XPL-021 are each split into outlines with one ID, and XPL-015 into a relabel and a fork |
| [`sleep.feature`](sleep.feature) | 12 | Sleep TMR-001–010 · explaining a sleeping run XPL-022, XPL-026 |
| [`timeouts.feature`](timeouts.feature) | 23 | Step timeouts TMR-020–029 · run timeouts TMR-030–039 · explaining a timeout XPL-023–025 |

IDs missing from these ranges are unassigned, except EVT-005, which is retired. `serve.feature` and `cli.feature`, the `HOST-nnn` and `CLI-nnn` scenarios of the binary and its CLI, are in [`ironflowx/ironflow`](https://github.com/ironflowx/ironflow) (D85). The app suite also runs the vendored `events.feature` and `tenancy.feature` against the binary. Foundation runs every file in the table above on the engine in process and through its HTTP door, with the `@local` cases run on the engine only. Foundation's `conformance` job runs the app suite against each foundation PR that is not only `docs/` and Markdown, at the app branch `ci/app-ref` names (D122).

Each scenario of 0.1, in `events.feature`, is mapped to the spec stories that own it in [Spec 4, "Behavior coverage"](https://github.com/ironflowx/foundation/blob/93f0bb261276d7522180d7307464256239a44030/docs/milestones/0.1-ledger/specs/04-ledger.md#behavior-coverage). The [coverage sweep](https://github.com/ironflowx/foundation/blob/a192bdb8f63e08ef85cf4549ffeac8c3f3dc7907/docs/behaviors/coverage.md), a dated planning record of the first release, lists the items deferred to later releases for when they are drafted.

## How they run

The steps call `Operations`, never a URL or a status code:

| Adapter | Drives | When |
|---|---|---|
| The engine (`Engine`) | An engine in the test's process, on a temporary directory, with a `ManualClock` | Every PR: every file, including cases tagged `@local` |
| Proto client (`Client`) | An `ironflowx-doors` router over an engine in the test's process, opened by each scenario on a fresh directory and served on `127.0.0.1:0`; for `@door:http`, an engine served by `ironflowx-host` | Every PR: every file again, but for what is `@local` |

Through the door, "a fresh environment" and "a fresh engine directory" are an engine opened on a fresh directory with the machine's clock, as a host opens it (in `functions.feature`, `execution.feature`, `explain.feature`, `sleep.feature` and `timeouts.feature`, with the scenario's `ManualClock`, so a step can move time under either adapter, and no timer driver: the app's binary adapter is the one that waits real seconds, but for TMR-038, below); "the bootstrap key" is the key that open minted; and "now", "in one hour" and "an hour ago" are the machine's clock, read once per scenario, so ACC-010's creation time is checked to lie between that and the answer. "A client" and "another client" call through the scenario's one `Client`. `Client` refuses EVT-016's two rows that are not UTF-8 itself.

The runner is the `cucumber` crate, in an unpublished workspace crate (D20). It runs the files in this folder in place; they are not copied. It fails unless the `.feature` files here are exactly those its `SCENARIOS` table names, each with that many scenario declarations (before outline expansion), so a new scenario updates its count and a new file is added there (`crates/ironflowx-behaviors/tests/behaviors.rs`). Each file runs on its own World: an engine each, or an engine and its door. The engine adapter covers every scenario but those tagged `@door:http`. All scenarios without `@local` run again through the door. The runner checks the number of passing cases, counting each outline example separately. Run the scenarios with `cargo test -p ironflowx-behaviors --locked --test behaviors`. With `BEHAVIORS_TAG=@<ID>` set, it runs only the scenarios with that tag, on both adapters, and checks, in place of the counts, that none failed and that the cases passed on each adapter are those the files tag, counted apart from the filter; `ci/stable.sh` runs one scenario under load so.

**Pending.** The runner counts and reports `@pending` scenarios and outline examples separately in `functions.feature`, `execution.feature`, `journal.feature`, `fork.feature`, `relabel.feature`, `explain.feature`, `sleep.feature` and `timeouts.feature`. Skipped and failed cases count as pending, and a passing pending case fails the suite. The expected count is zero for the first three files under either adapter. `fork.feature` has none. In `relabel.feature` and `explain.feature` it is zero. `sleep.feature` has none. In `timeouts.feature` the step timeouts, retried (TMR-020 to TMR-023, TMR-026 to TMR-029, TMR-034 and XPL-023, [#361](https://github.com/ironflowx/foundation/issues/361)) and final (TMR-024 and TMR-025, [#362](https://github.com/ironflowx/foundation/issues/362)), TMR-030, TMR-031, TMR-033 and both rows of TMR-039, and TMR-032, TMR-035 to TMR-037, XPL-024 and XPL-025 ([#359](https://github.com/ironflowx/foundation/issues/359)) are built; TMR-038 ([#363](https://github.com/ironflowx/foundation/issues/363)) is built, through the door only; none is `@pending`, and TMR-028, TMR-033 and TMR-037 are `@local`. The runner counts a case by its own tags, an outline example's with its `Examples` block's, under the filter too.

The [execution model](../invariants.md#execution-model) complements the scenarios with generated
histories at the ledger. It varies executors, repeated requests, lease takeovers, clock changes,
forks and relabels, and from 0.6 sleeps, timeouts, fires and reopens, checks every run's journal,
explanation, `next`s and timers after each command, and checks the same run reads and journals
after a rebuild.

Run these scenarios from the repository before rehearsing a release (D125).
The behavior runner and its feature files are workspace test inputs.

## Conventions

- Each scenario has a stable ID (`@EVT-nnn`, `@ACC-nnn`, `@FUN-nnn`, `@EXE-nnn`, `@JRN-nnn`, `@FRK-nnn`, `@XPL-nnn` or `@TMR-nnn`) and the release tag that added it. The function and execution scenarios use `@release-0.4`, except EXE-055, which uses `@release-0.5`, as the event scenarios EVT-070–077 and the journal, fork, relabel and explain scenarios do; the sleep and timeout scenarios, and XPL-022 to XPL-026, use `@release-0.6`; JRN-018 to JRN-023 use `@release-0.7`. IDs are never reused.
- A quoted table cell is a JSON string literal after Gherkin unescaping. A data cell is the JSON sent, byte for byte, but for event-stream data, whose cell is a quoted string whose bytes are sent (EVT-070–072).
- A data or metadata cell that starts `built:` describes its input (`built: 128 nested arrays`, `built: a string holding the byte 0xFF`), and the step builds it: a feature file is UTF-8 and cannot hold an invalid byte itself. A description the step does not know fails the step; it is never sent as data.
- Lengths count UTF-8 bytes. Sizes are the bytes of the JSON as sent. The size limits the scenarios name are the constants of `ironflowx_core::limits` (D120). `check_emit`, which answers as event rules answer an admitted emit, without a submit, is proven by a test in `ironflowx-operations` over each event rule's refusal (LED-3), not by a scenario.
- In `events.feature`, "a fresh environment" is `Engine::open` on a temporary directory, "a client" is a call holding the bootstrap key, and "another client" is a call on the same engine holding a key the bootstrap key created with all four scopes. EVT-055's other incarnation is a bare `Ledger` with the same ID and a new token, written as an embedder (D36).
- EVT-013's owned names include the engine's own events, `ironflowx.run.completed` and `ironflowx.run.failed` (D118), which only the engine appends. A test in `ironflowx-events` shows each refused as EVT-013's names are (RUN-14); EVT-013's examples stay as they are, since `ironflowx/ironflow` runs this file as vendored.
- "N days ago", "N hours pass" and "the clock reads" step the `ManualClock`.
- In `journal.feature`, "the operator" is the builder of `execution.feature`, holding `read` and `write`; a journal entry's "by" is compared with the `key:<id>` `Whoami` names; "the run's journal" is every page of it, read by following `next`, and "its first page" one read with no cursor or limit; "the pages read" are those since the last read with no cursor; "replaying the entries" is `ironflowx_execution::replay` over the entries read, compared with `GetRun` but for the lease deadline, which a renewal moves without an entry.
- In `functions.feature` and `execution.feature`, "a fresh engine" is `Engine::open` on a temporary directory with a `ManualClock`, under either adapter, the door's included, and "the builder puts the same definition again" first steps that clock a second; "a builder" holds `read` and `write`, made by the step that names it or, in `execution.feature`, when the function is put; "an executor" holds `execute` alone, and "an executor with another key", "another executor" and "another execution" a second such key; "N seconds pass" and a deadline that passed step the `ManualClock`. "Claims" does not wait. A run's input is JSON `null` until `StartRun` takes one.
- In `timeouts.feature`, but for TMR-038, "the engine fires its timers" calls `fire_due` with a limit of 500 on the engine the test holds, under either adapter: through the door too, since fire is no operation; "the builder" and "the operator" are the builder's key, and "the execution's next call" is its `CompleteRun`. An execution claims with a 30 second lease unless the scenario names one, so a 30 second step timeout is its own effective deadline, and "its step timed out" moves the clock past the effective deadline and fires (decided on [#354](https://github.com/ironflowx/foundation/issues/354): with the default lease of 60 s, TMR-020 could not pass and TMR-034 would test nothing).
- `@door:http`: the scenario needs a served engine, so it runs through the door adapter only, and its case counts there alone, under `BEHAVIORS_TAG` too. TMR-038 is the one: "the engine is served with a host clock" closes the Background's engine and serves a fresh one on the machine's clock with `ironflowx-host`'s `serve`, so its timer driver fires, makes the Background's keys again on it, and "3 seconds pass with no call" waits real seconds; "the run reads failed" then checks the deadline, not a time on the scenario's clock. `ironflowx-behaviors` takes `ironflowx-host` as a test-only dependency for it (D180). The other scenarios run no driver under either adapter (decided on [#354](https://github.com/ironflowx/foundation/issues/354)).
- `@local`: the scenario needs a fixture only the engine adapter has (the clock, but in `functions.feature`, `execution.feature`, `explain.feature`, `sleep.feature` and `timeouts.feature`, whose "is due", "deadline passed" and "the clock moves" step the engine's `ManualClock` under either adapter; a second incarnation, the data directory, what `open` returns), so it does not run through the door.
- In `tenancy.feature`, "opened", "closed" and "reopened" are `Engine::open` and `close` on the scenario's directory; "the bootstrap key" is the key the first open returned, or the seed it was given; a seed is a well-formed key the step builds; "a client with a `<scope>` key" holds a key the bootstrap key created with exactly those scopes.

### Scenario details

- EXE-036 compares the committed log before and after the repeated call through either adapter.
- A cursor holds a position only; a list by name sends the name with each request, and a cursor followed without it lists every name from that position (EVT-077, D131). A wire `GetEvent` naming both an ID and a key, or neither, is not a scenario: the Rust request cannot express it, and `ironflowx-doors`' `get_event_refuses_both_selectors_or_neither` refuses it on each protocol.
- EXE-055 lists `ironflowx.run.failed` by name, so `events.feature`, which `ironflowx/ironflow` runs vendored, needs no run steps.
- EXE-052, EXE-053 and EXE-054 are `@local`. EXE-052 checks a retry one millisecond before and exactly at its due time after reopening. In EXE-053 the run is due at its start, stamped by the event clock an hour ahead of the clock that was set back. EXE-054 closes the engine, steps its clock 60 s and opens it again on the same root.
- EXE-006 and EXE-007 wait in real time under either adapter. EXE-006's claim sends no wait, so it uses the default 20 s wait, and its run is started once the engine clock has signaled that the claim has been admitted and has read for due runs, so the claim has found nothing and waits. The step checks that the claim returns that run, and does not time the claim's wake: the first thing a woken claim does that a test can see is its next clock reading, after its read's query, and a loaded machine can make that query take longer than the 5 s that a claim that missed the commit sleeps. `ironflowx-operations`' `a_waiting_claim_takes_the_run_an_emit_creates` and `a_commit_between_the_read_and_the_wait_wakes_the_claim` time the wake (RUN-16).
- TMR-002's claim waits in real time under either adapter: it must stay unanswered while the engine's clock is read three times, and then "the clock reaches the due time" steps the `ManualClock` to the sleep's due time, which the claim finds at its next read, within 5 seconds.
- JRN-019 to JRN-022 read the run in real time under either adapter. JRN-019 and JRN-021 ask a 20 s wait, JRN-020 a 1 s wait, and JRN-022 an absent or 0 wait. "Without waiting" is under 4 s, well before 20 s, as a waiting claim's bound; JRN-020 waits at least its 1 s. JRN-021's read is sent with the step's completion once the engine clock has signalled its admission, its read and the admission after it, so it has found the run unchanged and waits; it must answer the completed step's length before the end of its wait.
- JRN-013 is `@local`: it closes the engine, deletes every `read.db` file under its directory and opens it again on the same root.
- FUN-010 and EXE-050 use `ListRuns` and read every page, two runs at a time. FUN-022 uses the same operation to check that no run of "refund" exists.
- FRK-038 lists runs by `code` (D139) across a relabel. `ironflowx-behaviors`' `tests/runs_by_code.rs` keeps the filter's edges: `code` with `status`, a label no run has, one outside a label's rules, and paging.
- A refusal as not found names what the call named, a run or a function. A conflict on a start's or a fork's idempotency key has its own reason, `idempotency_key_other_function`, message and hint, the same from both (FRK-009, FRK-021).
- FRK-001's and FRK-011's "the source is as it was, but for one journal entry more" compares the source's `GetRun` before and after the fork in every field but its journal length, which must be one higher: the fork's `forked` entry on the source raises it (D186).
- FRK-008 checks the run a repeated fork key answers has the first fork's one carried step, not the second's none; FRK-020 checks that a repeat's refusals leave the source's journal with one `forked` entry.
- FUN-003's last step claims both code labels and gets an empty answer. It catches an emit that creates a run of a function whose current definition has no matching trigger.
- FUN-011 and FUN-012 count claims of the function's label without waiting, until a claim is empty. FUN-012 also checks that the claims carry the two stored events in order.
- EXE-038 checks the body failure count. EXE-034 checks the first step attempt after a lost lease.

## Not yet

| Left out | Where |
|---|---|
| Emits attributed to a run, paging back toward newer events, event totals, listing distinct event names | After 0.4 |
| Cancelling a run, waiting for an event, invoking a function from a step | 0.8 |
| WASM FaaS containers and pure WASM plugins | 0.9 |
| Keys limited to some functions | 0.10 |
| Concurrency limits, cron, debounce, priorities | 0.11 |
| Wildcard and metadata-filtered triggers; event filters other than one exact name | 0.15 |
| Deleting a run or its data | 0.16 |
| Payloads over 512 KiB: data stored beside an event or run and referenced from it | After M0, a release of its own |
| Parallel steps; deleting a function; triggers on the engine's own events | Not scheduled |
| HTTP push executors; approval requests as an engine feature; language SDKs; code stored in the ledger | Not planned |
| Users, roles, policies, audit, a key's last use, more than one environment | 0.10 |
| A key in a live-stream handshake | 0.15 |
| Durability under abrupt process death | [The crash test](../invariants.md#crash-test) proves it |
| The execution service as 0.4 has it: an executor cannot tell a fork or a relabelled run, but that a `ReleaseRun` from an execution a relabel ended is `Conflict` (FRK-040) | OPR-9 in [Invariants](../invariants.md): `ci/execution-descriptor.sh`, and the app's `executors.feature` |
| Execution request limits, lost lease replies and retry wakes | Integration tests under RUN-12, RUN-13 and RUN-16 in [Invariants](../invariants.md) |
| Scenarios for the host helper's readiness, access log, and drain then close (D133) | `ironflowx-host`'s integration tests, `tests/readiness.rs`, `tests/logging.rs` and `tests/serve.rs` |
| Nothing fires before its effective deadline, at every boundary | TMR-1: `a_step_timeout_fires_at_its_effective_deadline_not_before` and `a_deadline_is_due_at_it_earliest_first` in `ironflowx-execution`'s `tests/rules.rs`, and the execution model ([Invariants](../invariants.md)) |
| Every passed deadline whose run's journal has room for its fire (one free journal number for a run timeout, two for any step timeout, one that would be retried included, D188) fires in a batch with room for it, earliest first | TMR-2: `twelve_hundred_overdue_runs_drain_in_three_fires_by_run_id` in `ironflowx-behaviors`' `tests/run_timeouts.rs`, and the execution model |
| The race between a late report and a fire, and every call's answer after each kind of timeout | TMR-3: `every_call_after_each_kind_of_timeout` in `tests/rules.rs`, and the execution model, which interleaves calls and fires at random |
| A 0.5 executor works unchanged | TMR-9: OPR-9's check, `ci/execution-descriptor.sh`, and the app's `executors.feature` with the 0.5 reference executors |
| A fire's record stays under the append cap | RUN-12: `a_full_fire_is_one_record_under_the_cap` in `ironflowx-cell` and `a_step_timeouts_entry_at_its_largest` in `tests/rules.rs` |
| A test-mode engine whose clock a test moves through the door | The testing row after 0.6 |
| Timers under clock skew and storage faults | The M0 gate's seeded simulation |
| No `Call` can act as the engine (`embedder:engine`) | No call carries the engine's maker, so no scenario can try: TMR-8's unit tests and lint in [Invariants](../invariants.md) (D165) |
| The embedder's call as a scenario | In process only, and no door carries it, so the proto client adapter cannot run it: a test per operation in `ironflowx-operations`' `tests/embedder.rs` proves it (TEN-1, TEN-6, D121) |
| What a restart does with its read store: keeps one that matches its log, rebuilds one that diverged from it whatever its last record holds, and refuses one ahead of it or a log in another format | LED-8 and LED-12: the deterministic tests and the crash test (`../invariants.md`) |
