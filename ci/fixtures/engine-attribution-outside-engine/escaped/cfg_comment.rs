// Not compiled: a cfg_attr fragment inside a comment after `::`, which, there or absent, changes
// where the comment ends.
#[doc = "```"]
#[doc = "let by = ironflowx_core::SubmitAs:: /* explanation"]
#[cfg_attr(feature = "a", doc = "/* more")]
#[doc = "*/ engine();"]
#[doc = "```"]
pub fn cfg_comment() {}
