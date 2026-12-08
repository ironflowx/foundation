# Protocol

| Call | Answer | Do |
|---|---|---|
| `BeginStep` | `outside` | A table before the obligations: not read |

<a id="obligations"></a>

## What to do with each answer

| Call | Answer | Do |
|---|---|---|
| <a id="claim-empty"></a>`ClaimRun` | No `claim` | Claim again |
| <a id="claim-claim"></a>`ClaimRun` | `claim` | Run the code |
| <a id="begin-run"></a>`BeginStep` | `run { attempt, timeout_at }` | Do the work |
| <a id="begin-completed"></a>`BeginStep` | `completed { output }` | Go on |
| <a id="begin-failed"></a>`BeginStep` | `failed { error }` | Go on or end |
| <a id="begin-ended"></a>`BeginStep` | `ended { run }` | Stop |
| <a id="begin-run-for-sleep"></a>`BeginStep` with a sleep | `run`, from an older engine | A case of a call, not its answer |
| <a id="begin-sleeping"></a>`BeginStep` | `sleeping { due_at }` | Stop |
| <a id="complete-step-completed"></a>`CompleteStep` | `completed { output }` | Go on |
| <a id="complete-step-failed"></a>`CompleteStep` | `failed { error }` | Go on |
| <a id="fail-step-retry"></a>`FailStep` | `retry { due_at }` | Stop |
| <a id="fail-step-failed"></a>`FailStep` | `failed { error }` | Go on |
| <a id="fail-step-completed"></a>`FailStep` | `completed { output }` | Go on |
| <a id="complete-run-ended"></a>`CompleteRun` | `ended { run }` | Done |
| <a id="fail-run-retry"></a>`FailRun` | `retry { due_at }` | Stop |
| <a id="fail-run-ended"></a>`FailRun` | `ended { run }` | Done |
| <a id="heartbeat-renewed"></a>`Heartbeat` item | `renewed { lease_until }` | Go on |
| <a id="heartbeat-error"></a>`Heartbeat` item | `error` | Handle it |
| <a id="release-due-at"></a>`ReleaseRun` | `due_at` | Done: a `\|` in a cell is a pipe, not a cell's end |
| <a id="conflict-lease"></a>Any call naming a lease | `Conflict` | Stop: no reason |
| <a id="unavailable"></a>Any call | `Unavailable`, otherwise | Send it again: a reason it does not know counts as none |

A caller meets these refusals by reason:

| Call | Answer | Do |
|---|---|---|
| <a id="idempotency-key-other-function"></a>`StartRun`, `ForkRun` | `Conflict`, `idempotency_key_other_function` | Use another key |
| <a id="run-ended"></a>`RelabelRun` | `Conflict`, `run_ended` | Fork it |
| <a id="run-held"></a>`RelabelRun` with `if_unheld` | `Conflict`, `run_held` | Wait |
| <a id="draining"></a>`ClaimRun` | `Unavailable`, `draining` | Claim no more |
| <a id="lease-lost"></a>`ReleaseRun` | `Unavailable`, `lease_lost` | Claim again |
| <a id="lease-taken"></a>`ReleaseRun` | `Unavailable`, `lease_taken` | Stop |
| <a id="engine-full"></a>`ClaimRun` | `Unavailable`, `engine_full` | Claim later |
| <a id="run-moved"></a>`RelabelRun` | `Conflict`, `run_moved` | Read the run again |
| <a id="engine-busy-conflict"></a>`ClaimRun` | `Conflict`, `engine_busy` | Wait |
| <a id="engine-busy-unavailable"></a>`ClaimRun` | `Unavailable`, `engine_busy` | Claim later |

<!-- A comment is not read: this row has two cells, which the check would refuse.
| `ClaimRun` | `claim` |
-->

```
| A fenced block is not read: this row has no closing pipe
```

~~~
| `ClaimRun` | `claim` |
~~~

## After the obligations

| Call | Answer | Do |
|---|---|---|
| `FailRun` | `not_an_answer` | A table after the obligations: not read |
