//! Optimistic, undoable operations (DESIGN.md §2.5 step 5).

use crate::{MessageId, Timestamp};
use serde::{Deserialize, Serialize};

/// Length of the undo window in milliseconds.
pub const UNDO_WINDOW_MS: i64 = 5_000;

/// Identifier of a pending operation, unique per database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OpId(pub u64);

/// What an operation does to its targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpKind {
    /// Move to Trash.
    Delete,
    /// Move to Archive.
    Archive,
    /// Move to Junk and set `$Junk`.
    Spam,
    /// Move back to INBOX and clear `$Junk`.
    NotSpam,
    /// Set (`true`) or clear (`false`) `\Seen`.
    MarkRead(bool),
    /// Set or clear `\Flagged`.
    Star(bool),
}

impl OpKind {
    /// Text for the undo toast, e.g. "Moved to Trash".
    pub const fn toast_text(&self) -> &'static str {
        match self {
            Self::Delete => "Moved to Trash",
            Self::Archive => "Archived",
            Self::Spam => "Marked as spam",
            Self::NotSpam => "Marked as not spam",
            Self::MarkRead(true) => "Marked as read",
            Self::MarkRead(false) => "Marked as unread",
            Self::Star(true) => "Starred",
            Self::Star(false) => "Unstarred",
        }
    }
}

/// An operation waiting for its undo window to expire, or for the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOp {
    /// Unique id.
    pub id: OpId,
    /// Kind.
    pub kind: OpKind,
    /// Messages it applies to (all in one account).
    pub targets: Vec<MessageId>,
    /// Not executed before this instant (creation + [`UNDO_WINDOW_MS`]).
    pub not_before: Timestamp,
    /// Failed execution attempts so far.
    pub attempts: u32,
}
