//! Purity fixture (TMR-10): execution rules' `due` reading the host clock in place of the time
//! the writer hands it. `ci/must-reject.sh` requires clippy, under execution rules' bans, to refuse
//! it. Its header matches the pure crates' lib.rs.

// Purity (LED-15): forbid, so an inner #[allow] cannot switch these off.
#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_methods, clippy::disallowed_types)]
#![forbid(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

/// Each deadline that has passed, by the host's clock: what `due` must never do.
pub fn due(deadlines: &[u128]) -> Vec<u128> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    deadlines.iter().copied().filter(|&d| d <= now).collect()
}
