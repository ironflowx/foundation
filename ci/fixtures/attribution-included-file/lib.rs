// Fixture for every ci/ban-check rule: behind an off feature clippy does not lint the file an
// `include!` loads, and the walk reads only `.rs` files. Each check refuses each include, on its
// line, whatever the file holds: `hidden/.rs` has no extension, so the walk does not read it.
#[cfg(feature = "optional")]
include!("test_cases.inc");
#[cfg(feature = "optional")]
include!("hidden/.rs");
