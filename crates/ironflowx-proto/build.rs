//! Compiles the proto when a wire feature is on, with no `protoc` and no `buf` (D51).

fn main() {
    #[cfg(feature = "__wire")]
    wire();
}

#[cfg(feature = "__wire")]
fn wire() {
    const FILES: [&str; 8] = [
        "ironflowx/v1/environment.proto",
        "ironflowx/v1/error.proto",
        "ironflowx/v1/event.proto",
        "ironflowx/v1/execution.proto",
        "ironflowx/v1/function.proto",
        "ironflowx/v1/identity.proto",
        "ironflowx/v1/key.proto",
        "ironflowx/v1/run.proto",
    ];
    // The inputs: the proto files, and the variable that bounds connectrpc-build's decode of the
    // set. connectrpc-build's own directives stay off: they also name the set, which this run
    // writes after Cargo dates the run. With them, Cargo finds the set changed at each build, runs
    // the script again and recompiles each crate on this one.
    println!("cargo::rerun-if-changed=proto");
    let limit = buffa_codegen::ELEMENT_MEMORY_LIMIT_ENV;
    println!("cargo::rerun-if-env-changed={limit}");
    let set = protox::Compiler::new(["proto"])
        .expect("the proto directory")
        .include_imports(true)
        .include_source_info(true)
        .open_files(FILES)
        .expect("the proto compiles")
        // Not `file_descriptor_set()`, which drops custom options.
        .encode_file_descriptor_set();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let path = out.join("descriptors.bin");
    std::fs::write(&path, set).expect("OUT_DIR is writable");
    connectrpc_build::Config::new()
        .descriptor_set(path)
        .emit_rerun_directives(false)
        .files(&FILES)
        .include_file("wire.rs")
        .gate_client_feature(true)
        .compile()
        .expect("the wire code generates");
}
