# ironflowx-execution

The pure execution rules for Ironflow X. This crate decides how function definitions, triggers,
runs, leases, steps and retries change in response to commands. The ledger applies those changes
and handles storage. Embedders use the [`ironflowx` facade](https://crates.io/crates/ironflowx)
to run the engine.

See [the architecture](https://github.com/ironflowx/foundation/blob/main/docs/architecture.md#execution-rules)
for the rules and their relationship to the ledger.

`__tables-contract` is an internal, unstable feature for this repository's adapter tests. It
exposes the shared contract suite and in-memory tables for those tests.
