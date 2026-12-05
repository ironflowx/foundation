// Not compiled: a doc example rustdoc reads from concat!'s literals.
#[doc = concat!("```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```")]
pub fn concatenated() {}
