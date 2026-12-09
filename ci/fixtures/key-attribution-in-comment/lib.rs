//! Lint fixture that ci/no-key-attribution.sh must pass: comments and doc prose may name the
//! constructor, a doc example may call anything else, and an `include!` it can read passes.

/// Keys are attributed with [`SubmitAs::key`] (D36).
// SubmitAs::key is confined to the credentials crate.
pub fn documented() {}

/// ```
/// let who = ironflowx_core::SubmitAs::embedder("app")?;
/// ```
pub fn example() {}

#[cfg(feature = "optional")]
include!("cases.rs");
mod generated {
    include!(concat!(env!("OUT_DIR"), "/wire.rs"));
}
