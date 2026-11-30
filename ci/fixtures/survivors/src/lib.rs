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

/// Its first conjunct is killed; its second, and its order, survive.
pub fn claim() -> &'static str {
    "SELECT id FROM runs WHERE status = 'queued' AND due <= ?1 AND kind = ?2 ORDER BY due LIMIT 1"
}

/// Keeping `?1` survives; keeping `?5 - 1` is killed.
pub fn near() -> &'static str {
    "lease_until <= MIN(?1, ?5 - 1)"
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

#[cfg(test)]
mod tests {
    use super::*;

    fn twice(s: &str) -> Result<u32, Error> {
        Ok(checked(s)? * 2)
    }

    #[test]
    fn checked_refuses_a_bad_number() {
        assert_eq!(
            twice("x"),
            Err(Error("invalid digit found in string".into()))
        );
        assert_eq!(unchecked("2"), Ok(4));
        assert_eq!(unviable("ab"), Ok(2));
    }

    #[test]
    fn queries_hold_their_conditions() {
        assert!(claim().contains("AND due <= ?1"));
        assert!(near().contains("?1"));
        assert_eq!(shown("a"), "\"a\", really?");
        assert_eq!(listed![1, 2,], [1, 2]);
    }
}
