use std::fmt;

/// How a call failed. Every module and door reports failures with these kinds; the message
/// belongs to the module that produces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// A rule refused the request. The same request is refused the same way, unless it names
    /// an expiry that a clock set back makes valid.
    Invalid,
    /// No such resource, or its ID does not parse.
    NotFound,
    /// The outcome is unknown: of an emit, and the ledger is now unavailable until reopened; or,
    /// from the proto client, of a call that changes state, that may have reached the engine and
    /// that no engine answered.
    Unknown,
    /// The ledger failed and refuses every call until it is reopened; or the control plane failed
    /// this call, which can be retried at once, a `create_key` once the keys are listed (see
    /// [`Self::retryable`]), unless a call has panicked under its lock: then only after a reopen.
    /// Through a door, the engine is not open yet; from the proto client, no engine answered a
    /// read, no connection opened, or a `ListRuns` page by code label holds a run on another label,
    /// as an engine from before that filter answers.
    Unavailable,
    /// No key, or a key that is not valid for this environment.
    Unauthenticated,
    /// A valid key that lacks the operation's scope; the hint names it.
    PermissionDenied,
    /// A limit is reached; the hint, when there is one, says what frees room.
    ResourceExhausted,
    /// A fault of the server, not of the request; or, from the proto client, an engine too old to
    /// have the operation.
    Internal,
    /// The state the call relies on no longer holds (D106): an executor that lost its run must
    /// stop, or a start's or a fork's idempotency key made a run of another function (D102).
    Conflict,
}

impl ErrorKind {
    /// Every kind, once each, in the order they are declared: the list a client is told it may
    /// meet, and the one the proto client decodes a kind's name against.
    pub const ALL: [Self; 9] = [
        Self::Invalid,
        Self::NotFound,
        Self::Unknown,
        Self::Unavailable,
        Self::Unauthenticated,
        Self::PermissionDenied,
        Self::ResourceExhausted,
        Self::Internal,
        Self::Conflict,
    ];

    /// The kind's name in an error envelope or call log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::NotFound => "not_found",
            Self::Unknown => "unknown",
            Self::Unavailable => "unavailable",
            Self::Unauthenticated => "unauthenticated",
            Self::PermissionDenied => "permission_denied",
            Self::ResourceExhausted => "resource_exhausted",
            Self::Internal => "internal",
            Self::Conflict => "conflict",
        }
    }

    /// True only when the same request, sent again unchanged, may succeed and stores no second
    /// event. The error's hint, when there is one, says what to do, retryable or not;
    /// [`Self::Unavailable`] says when "at once" is not enough.
    ///
    /// It promises no second event, not no second key: a `create_key` that answered `Unavailable`
    /// may have stored its key, whose secret is then lost. List the keys before sending it again,
    /// and again after a reopen: a key whose commit is unsettled (D48) is listed only then, if it
    /// lands. Revoke the one no holder has.
    pub const fn retryable(self) -> bool {
        matches!(self, Self::Unavailable)
    }

    /// The exit code of a process that ends with this kind. 0 is success.
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Internal => 1,
            Self::Invalid => 2,
            Self::Unauthenticated => 3,
            Self::PermissionDenied => 4,
            Self::NotFound => 5,
            Self::Unknown => 6,
            Self::ResourceExhausted => 7,
            Self::Unavailable => 8,
            Self::Conflict => 9,
        }
    }
}

/// A text form that does not parse as the type it was parsed into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    what: &'static str,
}

impl ParseError {
    pub(crate) const fn new(what: &'static str) -> Self {
        Self { what }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}", self.what)
    }
}

impl std::error::Error for ParseError {}
