// Not compiled: rustdoc removes the common indent, so the fence is Rust; read as it stands, the
// prose's quote would hide the call from a lexer.
#[doc = r#"
    Prose with a "quote.
    ```rust
    let by = ironflowx_core::SubmitAs::engine();
    ```
"#]
pub fn indented() {}
