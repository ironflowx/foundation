// Fixture for ci/no-engine-attribution.sh: core's who.rs uses the engine's maker in code, which it
// may not, though its one doc example no longer does.
impl SubmitAs {
    /// ```
    /// let by: ironflowx_core::Emitter = "embedder:engine".parse().unwrap();
    /// ```
    pub fn engine() -> Self {
        Self(Who::Embedder(ENGINE.to_owned()))
    }
}

impl FromStr for Emitter {
    fn from_str(s: &str) -> Result<Self, ParseError> {
        Ok(SubmitAs::engine().into())
    }
}
