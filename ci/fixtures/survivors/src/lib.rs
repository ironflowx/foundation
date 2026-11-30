//! ci/survivors.sh's fixture: what becomes of each mutant is named beside it.

use std::num::ParseIntError;

#[derive(Debug, PartialEq)]
pub struct Error(String);

/// No default, so `.unwrap_or_default()` on it does not compile.
#[derive(Debug)]
pub struct NoDefault(usize);

fn number(s: &str) -> Result<u32, ParseIntError> {
    s.parse()
}

fn wrapped(s: &str) -> Result<NoDefault, Error> {
    Ok(NoDefault(s.len()))
}

/// Killed: a test sends a bad number.
pub fn checked(s: &str) -> Result<u32, Error> {
    let n = number(s).map_err(|e| Error(e.to_string()))?;
    Ok(n + 1)
}

/// Survives: no test sends a bad number.
pub fn unchecked(s: &str) -> Result<u32, Error> {
    let n = number(s).map_err(|e| Error(e.to_string()))?;
    Ok(n * 2)
}

/// Unviable.
pub fn unviable(s: &str) -> Result<usize, Error> {
    let w = wrapped(s)?;
    Ok(w.0)
}

/// Dropping `AND due <= ?1` is killed; dropping `AND kind = ?2`, and its order, survive.
pub fn claim() -> &'static str {
    "SELECT id FROM runs WHERE status = 'queued' AND due <= ?1 AND kind = ?2 ORDER BY due LIMIT 1"
}

/// Keeping `?1` survives; keeping `?5 - 1` is killed.
pub fn near() -> &'static str {
    "lease_until <= MIN(?1, ?5 - 1)"
}

/// Across lines: keeping `lease_until` is killed; keeping `?1 + 1` survives.
pub fn later() -> &'static str {
    "MAX(lease_until, \
     ?1 + 1)"
}

/// Inside '..', neither `AND` nor `,` is SQL: dropping `AND name = 'A AND B'` is killed;
/// dropping `AND b = ?2`, before `RETURNING`, survives; keeping `'a,b'` survives; keeping `x` is
/// killed.
pub fn quoted() -> &'static str {
    "UPDATE t SET x = MIN('a,b', x) WHERE a = ?1 AND name = 'A AND B' AND b = ?2 RETURNING id"
}

/// Killed: a test sends a bad number. Its test arm ends at its `,`, before the next arm's block.
pub fn arm(s: &str) -> Result<u32, ParseIntError> {
    match s {
        #[cfg(test)]
        "probe" => Ok(0),
        _ => {
            let n = number(s)?;
            Ok(n + 1)
        }
    }
}

/// A test field inside a struct; the impl after the struct is no test item.
pub struct Holder {
    #[cfg(test)]
    pub probe: u8,
    pub len: usize,
}

impl Holder {
    /// Killed: a test sends a bad number.
    pub fn count(s: &str) -> Result<u32, ParseIntError> {
        let n = number(s)?;
        Ok(n + 1)
    }
}

// None of these is a mutant: number(s)? in a comment, a debug format, a bound and a repetition.
pub fn shown<T: ?Sized + std::fmt::Debug>(t: &T) -> String {
    format!("{t:?}, really?")
}

#[macro_export]
macro_rules! listed {
    ($($x:expr),* $(,)?) => {
        [$($x),*]
    };
}

// A test item behind an attribute across lines, and one nested in it, before a `?` it still holds.
#[rustfmt::skip]
#[cfg(
    test
)]
mod inline {
    use super::*;

    #[cfg(test)]
    fn bad() -> &'static str {
        "x"
    }

    fn twice(s: &str) -> Result<u32, Error> {
        Ok(checked(s)? * 2)
    }

    #[test]
    fn checked_refuses_a_bad_number() {
        assert_eq!(twice(bad()), Err(Error("invalid digit found in string".into())));
    }
}

#[cfg(test)]
mod tests;
