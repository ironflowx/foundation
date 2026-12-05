// Not compiled: the forms only ci/no-engine-attribution.sh sees inside ironflowx-core, where
// clippy cannot resolve the path, or behind an off feature. `Self::engine` from a second impl block:
impl crate::SubmitAs {
    pub fn again() -> Self {
        Self::engine()
    }
}

// A renamed import, split by a comment, as a function value:
use crate::SubmitAs as S;

#[cfg(feature = "off")]
pub fn value() -> fn() -> S {
    S:: /* split */ engine
}
