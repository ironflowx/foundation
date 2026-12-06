// Fixture for ci/no-key-attribution.sh: each `doc =` value below is one it cannot read in full,
// so it refuses each, on its line, whatever the value holds.
#![doc = include_str!("../README.md")]
#[doc = concat!("```\n", "let who = ironflowx_core::SubmitAs::key(id);\n", "```")]
pub fn concatenated() {}
#[cfg_attr(feature = "off", doc = include_str!("guide.md"))]
pub fn behind_a_feature() {}
