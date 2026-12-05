// Not compiled: an empty turbofish, in a doc example and in code.
/// ```
/// let by = ironflowx_core::SubmitAs::engine::< >();
/// ```
pub fn turbofish() -> crate::SubmitAs {
    crate::SubmitAs::engine::<>()
}
