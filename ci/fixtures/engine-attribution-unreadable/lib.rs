// Fixture for ci/no-engine-attribution.sh: each `doc =` value below is one it cannot read in full,
// so it refuses each, on its line, whatever the value holds.
#[doc = concat!("```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```")]
pub fn concatenated() {}
#[doc = concat!("```rust", '\n', "let by = ironflowx_core::SubmitAs::engine();\n```")]
pub fn with_a_char() {}
#[doc = std::concat!("```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```")]
pub fn qualified() {}
#[doc = concat! { "```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```" }]
pub fn braced() {}
#[doc = r#concat!("```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```")]
pub fn raw() {}
#[doc = concat!("```rust\n", include_str!("body.md"), "```")]
pub fn nested() {}
#[doc = include_str!("guide.markdown")]
pub fn included() {}
#[doc = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/guide.md"))]
pub fn included_computed() {}
macro_rules! documented {
    ($doc:expr) => {
        #[doc = $doc]
        pub fn from_a_parameter() {}
    };
}
#[cfg_attr(feature = "off", doc = concat!("```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```"))]
pub fn behind_a_feature() {}
#[doc = 7]
pub fn a_number() {}
#[r#doc = concat!("```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```")]
pub fn raw_name() {}
#[r#cfg_attr(all(), doc = concat!("```\n", "let by = ironflowx_core::SubmitAs::engine();\n", "```"))]
pub fn raw_cfg_attr() {}
