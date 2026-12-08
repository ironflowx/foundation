//! The executor binary's scenarios as tests, one each, so `ci/stable.sh embed executor --exact
//! scenarios::tests::<name>` runs one under load. `cargo run --bin executor` runs them all.

#[allow(dead_code)]
#[path = "../src/bin/executor.rs"]
mod scenarios;
