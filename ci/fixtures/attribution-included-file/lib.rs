// Fixture for every ci/ban-check rule: behind an off feature clippy does not lint the file an
// `include!` loads, and the walk reads only `.rs` files. Each check refuses the include, on its
// line, whatever the file holds.
#[cfg(feature = "optional")]
include!("test_cases.inc");
