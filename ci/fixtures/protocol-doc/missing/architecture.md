# Architecture

### Refusal reasons

| Operation | Reason | Rule |
|---|---|---|
| `start_run`, `fork_run` | `idempotency_key_other_function` | The key started a run of another function: `Conflict`, `this key made a run of another function` |
| `relabel_run` | `run_ended` | The run has ended (`Conflict`) |
| Same | `run_held` | An execution holds the run (`Conflict`) |
| `claim_run` | `draining` | The engine is stopping (`Unavailable`) |
| `release_run` | `lease_lost`, `lease_taken` | Two reasons in a cell, of a kind named without backticks: Unavailable |
| `relabel_run` | `run_moved` | The run moved: a conflict, written lower-case |
| `claim_run` | `engine_busy` | `Conflict` while the run is held, `Unavailable` while the engine starts |
| `get_run` | `wait_without_seen_journal_length` | A wait without a length: `Invalid`, which asks for no row |

A second table under the same heading is read too.

| Operation | Reason | Rule |
|---|---|---|
| `claim_run` | `engine_full` | The engine holds too many claims (`Unavailable`) |

### After the table

| Operation | Reason | Rule |
|---|---|---|
| `outside` | `not_a_reason` | A table after the reasons' (`Conflict`): not read |
