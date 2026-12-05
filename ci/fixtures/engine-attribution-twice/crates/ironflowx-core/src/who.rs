// Fixture for ci/no-engine-attribution.sh: core's who.rs may show the engine's maker in one doc
// example, and here shows it in two.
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
