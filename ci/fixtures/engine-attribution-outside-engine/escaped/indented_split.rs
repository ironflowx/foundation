// Not compiled: an indented raw doc whose prose quote would hide a path split across two lines.
#[doc = r#"
    A " opens a quotation.

    ```rust
    let by = ironflowx_core::SubmitAs::
        engine();
    ```
"#]
pub fn indented_split() {}
