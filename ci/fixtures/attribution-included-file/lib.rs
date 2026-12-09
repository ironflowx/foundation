// Fixture for every ci/ban-check rule: behind an off feature clippy does not lint the file an
// `include!` or a `#[path]` loads, and the walk reads only `.rs` files. Each check refuses each,
// on its line, whatever the file holds (`hidden/.rs` has no extension, so the walk does not read
// it), an `include` renamed past it, and a module whose `#[path]` a macro may fill in.
#[cfg(feature = "optional")]
include!("test_cases.inc");
#[cfg(feature = "optional")]
include!("hidden/.rs");
#[cfg(feature = "optional")]
#[path = "test_cases.inc"]
mod cases;
use std::include as load;
macro_rules! module { ($m:meta) => { #[$m] mod helper; }; }
module!(path = "test_cases.inc");
