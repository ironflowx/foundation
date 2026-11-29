# ironflowx-codegen

A build-time generator for Ironflow X CLI commands. It reads a protobuf descriptor for the
`Operations` interface and generates command definitions from the schema and its annotations.
The [`ironflowx` application](https://github.com/ironflowx/ironflow) uses it to build the CLI.

The workspace integration test reads the canonical schema from the sibling `ironflowx-proto`
crate. Run it in a foundation checkout with `cargo test -p ironflowx-codegen --locked`.
