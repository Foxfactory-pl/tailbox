//! Error type of the crate.

use thiserror::Error;

/// Failure while parsing or building a message.
///
/// Parsing is deliberately tolerant: only input that contains nothing usable at all is
/// rejected. Building fails when the [`Draft`](tailbox_core::Draft) cannot be turned into a
/// valid message (no sender, no recipients, an address that would corrupt the header block).
///
/// ```
/// use tailbox_mime::{parse_message, MimeError};
/// assert_eq!(parse_message(b""), Err(MimeError::Empty));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MimeError {
    /// The input was empty or contained only whitespace.
    #[error("message is empty")]
    Empty,
    /// The parser could not find anything resembling a message.
    #[error("message could not be parsed")]
    Unparsable,
    /// The draft cannot be serialised (the text says why).
    #[error("invalid draft: {0}")]
    InvalidDraft(String),
    /// The message builder failed.
    #[error("failed to build message: {0}")]
    Build(String),
}
