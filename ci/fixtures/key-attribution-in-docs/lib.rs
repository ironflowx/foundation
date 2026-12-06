//! Fixture for ci/no-key-attribution.sh: a doc example rustdoc compiles calls the key's
//! constructor, which clippy does not lint. Each one below is refused on its line.
//!
//! ```
//! let who = ironflowx_core::SubmitAs::key(id);
//! ```

/// ```
/// let who = ironflowx_core::SubmitAs::key(id);
/// ```
pub fn outer() {}

/** ```
 * let who = ironflowx_core::SubmitAs::key(id);
 * ```
 */
pub fn block() {}

/// ```
/// # let who = ironflowx_core::SubmitAs::key(id);
/// ```
pub fn hidden() {}

#[cfg_attr(feature = "off", doc = "```\nlet who = ironflowx_core::SubmitAs::key(id);\n```")]
pub fn behind_a_feature() {}

/// ```
/// include!("../examples.inc");
/// ```
pub fn included() {}
