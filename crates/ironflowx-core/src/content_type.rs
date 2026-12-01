use std::fmt;
use std::str::FromStr;

use crate::ParseError;

/// What an event's data is, when it is not JSON (D138). An event without one holds JSON; one
/// with one holds its data as sent, and nothing reads inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentType {
    /// `text/event-stream`: UTF-8 text without NUL.
    EventStream,
}

impl ContentType {
    /// Its MIME type, as the wire and the read store hold it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EventStream => "text/event-stream",
        }
    }
}

/// Only the exact MIME types listed: `application/json`, parameters and other spellings are
/// refused, so absent is JSON's one spelling.
impl FromStr for ContentType {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> {
        match s {
            "text/event-stream" => Ok(Self::EventStream),
            _ => Err(ParseError::new("content type")),
        }
    }
}

impl fmt::Display for ContentType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
