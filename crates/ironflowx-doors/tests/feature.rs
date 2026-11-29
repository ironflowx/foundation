//! The `http` and `client` tests need the feature `http` (`required-features`), and Cargo skips
//! them without an error when it is off. This target needs no feature, so it runs and fails then.

#[test]
#[expect(
    clippy::assertions_on_constants,
    reason = "a test failure names the skipped targets; a const block would fail the build"
)]
fn the_http_feature_is_on_so_the_door_tests_run() {
    assert!(
        cfg!(feature = "http"),
        "the feature `http` is off, so Cargo skipped the `http` and `client` tests: \
         run with `--features http`"
    );
}
