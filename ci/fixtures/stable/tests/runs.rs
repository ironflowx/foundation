//! Fixture for `ci/stable.sh`: a test that always passes, and one that fails on its seventh run.

use std::fs::OpenOptions;
use std::io::ErrorKind;

#[test]
fn always_passes() {}

/// Each run claims the lowest free number in the directory `STABLE_FIXTURE_DIR` names, so the
/// seventh run fails, however many run at once.
#[test]
fn fails_on_the_seventh() {
    let dir = std::env::var("STABLE_FIXTURE_DIR").expect("STABLE_FIXTURE_DIR names a directory");
    let mut run = 1;
    loop {
        let claim = OpenOptions::new().write(true).create_new(true).open(format!("{dir}/{run}"));
        match claim {
            Ok(_) => break,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => run += 1,
            Err(e) => panic!("{dir}: {e}"),
        }
    }
    assert_ne!(run, 7, "the seventh run fails");
}
