// Not compiled: two cfg_attr fences of which rustdoc sees one; joined, the text fence hides the
// Rust one.
#[cfg_attr(feature = "a", doc = "```text")]
#[cfg_attr(not(feature = "a"), doc = "```rust")]
#[doc = "let by = ironflowx_core::SubmitAs::engine();"]
#[doc = "```"]
pub fn exclusive() {}
