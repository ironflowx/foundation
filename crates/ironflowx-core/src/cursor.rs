//! A page's cursor, as every list writes one: `<incarnation token>.<last item returned>`, an
//! encoding, not a signature. The token holds no `.`; what follows it may. Each list reads back
//! only the form it writes, so a cursor of another incarnation, or another list's, is refused
//! where its last item does not read as one of this list's.

use std::fmt;

use crate::IncarnationToken;

/// The cursor of a page whose last item is `last`.
pub fn write(token: IncarnationToken, last: impl fmt::Display) -> String {
    format!("{token}.{last}")
}

/// The last item a cursor names, as text, if it begins with `token` as it prints, then a `.`.
pub fn read(cursor: &str, token: IncarnationToken) -> Option<&str> {
    let (t, last) = cursor.split_once('.')?;
    (t == token.to_string()).then_some(last)
}

/// The last sequence a cursor names, if it is [`read`]'s and its last item is a sequence as
/// [`write()`] prints one: no sign, no leading zeros.
pub fn read_sequence(cursor: &str, token: IncarnationToken) -> Option<u64> {
    let last = read(cursor, token)?;
    let sequence: u64 = last.parse().ok()?;
    (last == sequence.to_string()).then_some(sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(hex: &str) -> IncarnationToken {
        hex.parse().unwrap()
    }

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn a_cursor_reads_back_what_it_wrote() {
        let t = token(A);
        assert_eq!(write(t, 42), format!("{A}.42"));
        assert_eq!(read_sequence(&write(t, 42), t), Some(42));
        assert_eq!(read_sequence(&write(t, u64::MAX), t), Some(u64::MAX));
        // A name may hold a dot: only the first one ends the token.
        assert_eq!(read(&write(t, "a.b"), t), Some("a.b"));
    }

    #[test]
    fn only_this_incarnation_s_token_as_it_prints() {
        let t = token(A);
        assert_eq!(read(&format!("{B}.1"), t), None);
        assert_eq!(read(&format!("{}.1", A.to_uppercase()), t), None);
        assert_eq!(read(&format!("{A}1"), t), None);
        assert_eq!(read(&format!(".{A}.1"), t), None);
        assert_eq!(read(&format!("{A}.1"), t), Some("1"));
    }

    #[test]
    fn a_sequence_has_no_sign_no_leading_zero_and_fits() {
        let t = token(A);
        for last in [
            "+1",
            "-1",
            "01",
            "",
            " 1",
            "1 ",
            "18446744073709551616",
            "x",
        ] {
            assert_eq!(read_sequence(&format!("{A}.{last}"), t), None, "{last:?}");
        }
        assert_eq!(read_sequence(&format!("{A}.0"), t), Some(0));
    }
}
