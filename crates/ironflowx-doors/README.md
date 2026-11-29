# ironflowx-doors

Transport adapters for the Ironflow X `Operations` interface. Enable the `http` feature to serve
an implementation over Connect, gRPC and gRPC-Web. An app supplies the implementation and runs
the HTTP server.

The [`ironflowx` application](https://github.com/ironflowx/ironflow) uses this crate to serve the
engine and ships the command-line binary.

Run the HTTP integration tests from the unpacked crate with `cargo test --features http`. Without
the feature, Cargo skips them silently, so the guard in `src/lib.rs` fails.
