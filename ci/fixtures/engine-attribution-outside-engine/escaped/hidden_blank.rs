// Not compiled: a hidden line of `#` and a tab, which rustdoc reads as empty, inside a path.
/// ```
/// let by = ironflowx_core::SubmitAs::
/// #	
/// engine();
/// ```
pub fn hidden_blank() {}
