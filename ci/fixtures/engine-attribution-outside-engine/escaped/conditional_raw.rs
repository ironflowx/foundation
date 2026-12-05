// Not compiled: two cfg_attr fences of which rustdoc sees one, so either way the call is Rust;
// joined, the bare one would close the other.
#[cfg_attr(not(feature = "a"), doc = "```rust")]
#[r#cfg_attr(feature = "a", doc = "```")]
#[doc = "let by = ironflowx_core::SubmitAs::engine();"]
#[doc = "```"]
pub fn conditional() {}
