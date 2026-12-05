// Fixture for ci/no-engine-attribution.sh: core's who.rs may hold one use, its example, and here
// holds a second, a production call.
impl SubmitAs {
    /// ```
    /// let by = ironflowx_core::SubmitAs::engine();
    /// ```
    pub fn engine() -> Self {
        Self(Who::Embedder(ENGINE.to_owned()))
    }

    pub fn default_maker() -> Self {
        Self::engine()
    }
}
