# ironflowx-doors

Transport adapters for the Ironflow X `Operations` interface. Enable the `http` feature to serve
an implementation over Connect, gRPC and gRPC-Web. An app supplies the implementation and runs
the HTTP server: `router` serves the RPCs and the probes, or mount `rpc_routes` and
`probe_routes` in the app's own router, under a path prefix if it likes.

The [`ironflowx` application](https://github.com/ironflowx/ironflow) uses this crate to serve the
engine and ships the command-line binary.

Run the HTTP integration tests from the unpacked crate with `cargo test --features http`. Without
the feature, Cargo skips them silently, so the guard in `src/lib.rs` fails.
