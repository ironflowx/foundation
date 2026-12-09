# ironflowx-execution

The pure execution rules for Ironflow X. This crate decides how function definitions, triggers,
runs, leases, steps, sleeps, retries, timeouts, forks and relabels change in response to commands,
which timeouts are due at a time, when a `GetRun` wait ends, how many journal numbers a run keeps
for the engine to end it, replays a run's journal, and explains why a run is where it is. The ledger applies those changes and handles
storage. Embedders use the [`ironflowx` facade](https://crates.io/crates/ironflowx)
to run the engine.

See [the architecture](https://github.com/ironflowx/foundation/blob/main/docs/architecture.md#execution-rules)
for the rules and their relationship to the ledger.

`__tables-contract` is an internal, unstable feature for this repository's adapter tests. It
exposes the shared contract suite and in-memory tables for those tests.
