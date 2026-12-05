// Not compiled: a comment or a raw name between `::` and the name, in doc examples.
/// ```
/// let by = ironflowx_core::SubmitAs::/* split /* nested */ */ r#engine();
/// let by = ironflowx_core::SubmitAs:: // split
///     engine();
/// ```
pub fn comment_split() {}
