// Fixture for ci/no-engine-attribution.sh: core's who.rs may name the engine's maker once in its
// docs, and here names it twice.
impl SubmitAs {
    /// ```
    /// let by = ironflowx_core::SubmitAs::engine();
    /// ```
    pub fn engine() -> Self {
        Self(Who::Embedder(ENGINE.to_owned()))
    }

    /// ```
    /// let by = ironflowx_core::SubmitAs::engine();
    /// ```
    pub fn again() {}
}
