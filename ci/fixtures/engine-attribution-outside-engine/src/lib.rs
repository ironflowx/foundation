//! Lint fixture: a crate other than the engine attributes a submission to the engine (D165).
//! `ci/must-reject.sh` requires clippy to refuse it.

use ironflowx_core::SubmitAs;

pub fn acts_as_the_engine() -> SubmitAs {
    SubmitAs::engine()
}
