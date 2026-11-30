//! Out of line, behind `#[cfg(test)]` in lib.rs: none of its `?`s is a mutant.

use super::*;

fn counted(s: &str) -> Result<u32, ParseIntError> {
    Ok(Holder::count(s)? + 1)
}

#[test]
fn bad_numbers_are_refused() {
    assert_eq!(unchecked("2"), Ok(4));
    assert_eq!(unviable("ab"), Ok(2));
    assert!(counted("x").is_err());
    assert!(arm("x").is_err());
    assert_eq!(arm("probe"), Ok(0));
    assert_eq!(Holder { probe: 1, len: 2 }.probe + 1, 2);
}

#[test]
fn queries_hold_their_conditions() {
    assert!(claim().contains("AND due <= ?1"));
    assert!(near().contains("?1"));
    assert!(later().contains("?1 + 1"));
    assert!(quoted().contains("AND name = 'A AND B'"));
    assert!(quoted().contains("'a,b'"));
    assert_eq!(shown("a"), "\"a\", really?");
    assert_eq!(listed![1, 2,], [1, 2]);
}
