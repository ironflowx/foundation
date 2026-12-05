// Not compiled: a cfg_attr fragment, absent with the feature off, between `::` and the name.
#[doc = "```"]
#[doc = "let by = ironflowx_core::SubmitAs::"]
#[cfg_attr(feature = "a", doc = "embedder(\"app\").unwrap();")]
#[doc = "engine();"]
#[doc = "```"]
pub fn cfg_path_end() {}
