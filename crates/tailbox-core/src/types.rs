//! Domain types shared by every crate (DESIGN.md §2.3).
//!
//! All types are plain data: `Clone`, `Debug`, `serde`-serialisable, no IO.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Milliseconds since the Unix epoch (UTC). The only time type in the domain.
///
/// ```
/// use tailbox_core::Timestamp;
/// assert_eq!(Timestamp::from_secs(2).as_millis(), 2000);
/// ```
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Timestamp(pub i64);

impl Timestamp {
    /// Build from whole seconds.
    pub const fn from_secs(s: i64) -> Self {
        Self(s * 1000)
    }
    /// Build from milliseconds.
    pub const fn from_millis(ms: i64) -> Self {
        Self(ms)
    }
    /// Milliseconds since the epoch.
    pub const fn as_millis(self) -> i64 {
        self.0
    }
    /// Whole seconds since the epoch (floor).
    pub const fn as_secs(self) -> i64 {
        self.0.div_euclid(1000)
    }
    /// This instant moved forward by `ms` milliseconds.
    #[must_use]
    pub const fn plus_millis(self, ms: i64) -> Self {
        Self(self.0 + ms)
    }
}

/// Stable identifier of a configured account.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountId(pub String);

impl AccountId {
    /// Wrap a string.
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    /// Borrow the inner string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Transport security. Plaintext is deliberately not representable (DESIGN.md §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// Implicit TLS (IMAP 993, SMTP 465).
    Tls,
    /// STARTTLS upgrade (IMAP 143, SMTP 587).
    StartTls,
}

/// Host, port and security of one server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCfg {
    /// Host name.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Transport security.
    pub security: Security,
}

/// `OAuth2` provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OAuthProvider {
    /// Google (Gmail).
    Google,
    /// Microsoft (Outlook / Microsoft 365).
    Microsoft,
}

/// How an account authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "provider", rename_all = "lowercase")]
pub enum AuthKind {
    /// Password or app password stored in the secret store.
    Password,
    /// `OAuth2` with refresh token in the secret store.
    OAuth2(OAuthProvider),
}

/// Folder role (SPECIAL-USE or name heuristic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MailboxRole {
    /// Inbox.
    Inbox,
    /// Sent mail.
    Sent,
    /// Drafts.
    Drafts,
    /// Archive.
    Archive,
    /// Junk / spam.
    Junk,
    /// Trash.
    Trash,
    /// Any other folder.
    #[default]
    Other,
}

impl MailboxRole {
    /// Stable lowercase name used in the database.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Sent => "sent",
            Self::Drafts => "drafts",
            Self::Archive => "archive",
            Self::Junk => "junk",
            Self::Trash => "trash",
            Self::Other => "other",
        }
    }
    /// Inverse of [`MailboxRole::as_str`]; unknown strings map to `Other`.
    pub fn parse(s: &str) -> Self {
        match s {
            "inbox" => Self::Inbox,
            "sent" => Self::Sent,
            "drafts" => Self::Drafts,
            "archive" => Self::Archive,
            "junk" => Self::Junk,
            "trash" => Self::Trash,
            _ => Self::Other,
        }
    }
}

/// A configured account (no secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// Stable id.
    pub id: AccountId,
    /// Name shown in the sidebar.
    pub display_name: String,
    /// The account's own address.
    pub email: String,
    /// IMAP server.
    pub imap: ServerCfg,
    /// SMTP server.
    pub smtp: ServerCfg,
    /// Authentication kind.
    pub auth: AuthKind,
    /// Overrides for folder roles: role → folder path.
    #[serde(default)]
    pub special_folders: Vec<(MailboxRole, String)>,
}

/// A folder of an account together with its IMAP sync state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    /// Owning account.
    pub account: AccountId,
    /// Full IMAP path (e.g. `INBOX`, `[Gmail]/All Mail`).
    pub path: String,
    /// Role.
    pub role: MailboxRole,
    /// Current UIDVALIDITY (0 = unknown).
    pub uidvalidity: u32,
    /// Next UID the server will assign.
    pub uidnext: u32,
    /// Highest MODSEQ seen (CONDSTORE), if any.
    pub highestmodseq: Option<u64>,
}

impl Mailbox {
    /// A mailbox with no sync state yet.
    pub fn new(account: AccountId, path: impl Into<String>, role: MailboxRole) -> Self {
        Self {
            account,
            path: path.into(),
            role,
            uidvalidity: 0,
            uidnext: 0,
            highestmodseq: None,
        }
    }
}

/// Stable key of a message. A UIDVALIDITY change invalidates it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MessageId {
    /// Owning account.
    pub account: AccountId,
    /// Mailbox path.
    pub mailbox: String,
    /// UIDVALIDITY the UID belongs to.
    pub uidvalidity: u32,
    /// IMAP UID.
    pub uid: u32,
}

impl MessageId {
    /// Build an id.
    pub fn new(account: AccountId, mailbox: impl Into<String>, uidvalidity: u32, uid: u32) -> Self {
        Self {
            account,
            mailbox: mailbox.into(),
            uidvalidity,
            uid,
        }
    }
}

/// An e-mail address with optional display name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Address {
    /// Display name (decoded).
    pub name: Option<String>,
    /// `local@domain`.
    pub email: String,
}

impl Address {
    /// Address without a display name.
    pub fn new(email: impl Into<String>) -> Self {
        Self {
            name: None,
            email: email.into(),
        }
    }
    /// Address with a display name.
    pub fn named(name: impl Into<String>, email: impl Into<String>) -> Self {
        Self {
            name: Some(name.into()),
            email: email.into(),
        }
    }
    /// Name if present, otherwise the e-mail.
    pub fn display(&self) -> &str {
        match &self.name {
            Some(n) if !n.is_empty() => n,
            _ => &self.email,
        }
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.name {
            Some(n) if !n.is_empty() => write!(f, "{n} <{}>", self.email),
            _ => f.write_str(&self.email),
        }
    }
}

/// IMAP message flags as a bitset.
///
/// ```
/// use tailbox_core::Flags;
/// let f = Flags::SEEN | Flags::FLAGGED;
/// assert!(f.contains(Flags::SEEN));
/// assert!(!f.contains(Flags::DRAFT));
/// assert_eq!(f.without(Flags::SEEN), Flags::FLAGGED);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Flags(pub u8);

impl Flags {
    /// No flags.
    pub const EMPTY: Self = Self(0);
    /// `\Seen`
    pub const SEEN: Self = Self(1);
    /// `\Answered`
    pub const ANSWERED: Self = Self(1 << 1);
    /// `\Flagged` (starred)
    pub const FLAGGED: Self = Self(1 << 2);
    /// `\Deleted`
    pub const DELETED: Self = Self(1 << 3);
    /// `\Draft`
    pub const DRAFT: Self = Self(1 << 4);
    /// `$Junk`
    pub const JUNK: Self = Self(1 << 5);
    /// `$NotJunk` (set when the user marks a message as not spam).
    pub const NOT_JUNK: Self = Self(1 << 6);

    /// True when every bit of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    /// Union.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    /// Difference.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
    /// Apply an add/remove delta (remove wins on overlap).
    #[must_use]
    pub const fn apply(self, add: Self, remove: Self) -> Self {
        self.with(add).without(remove)
    }
    /// True when no flag is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// Parse an IMAP flag or keyword (`\Seen`, `$Junk`, case-insensitive). Unknown → `None`.
    pub fn from_imap(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "\\seen" => Some(Self::SEEN),
            "\\answered" => Some(Self::ANSWERED),
            "\\flagged" => Some(Self::FLAGGED),
            "\\deleted" => Some(Self::DELETED),
            "\\draft" => Some(Self::DRAFT),
            "$junk" | "junk" => Some(Self::JUNK),
            "$notjunk" | "notjunk" | "nonjunk" => Some(Self::NOT_JUNK),
            _ => None,
        }
    }
    /// IMAP names of the set flags, e.g. `["\\Seen"]`.
    pub fn to_imap(self) -> Vec<&'static str> {
        [
            (Self::SEEN, "\\Seen"),
            (Self::ANSWERED, "\\Answered"),
            (Self::FLAGGED, "\\Flagged"),
            (Self::DELETED, "\\Deleted"),
            (Self::DRAFT, "\\Draft"),
            (Self::JUNK, "$Junk"),
            (Self::NOT_JUNK, "$NotJunk"),
        ]
        .into_iter()
        .filter(|(f, _)| self.contains(*f))
        .map(|(_, n)| n)
        .collect()
    }
}

impl std::ops::BitOr for Flags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        self.with(rhs)
    }
}

/// Message importance from `X-Priority` / `Importance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    /// High.
    High,
    /// Normal (default).
    #[default]
    Normal,
    /// Low.
    Low,
}

/// One row of the message list (header cache entry).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    /// Stable key.
    pub id: MessageId,
    /// Sender.
    pub from: Option<Address>,
    /// Recipients (`To`).
    pub to: Vec<Address>,
    /// Subject (decoded; empty when missing).
    pub subject: String,
    /// `Date` header, or arrival time when missing.
    pub date: Timestamp,
    /// Flags.
    pub flags: Flags,
    /// Plain-text preview, at most [`PREVIEW_MAX_CHARS`] chars.
    pub preview: String,
    /// Has at least one non-inline attachment.
    pub has_attachments: bool,
    /// Size in bytes (`RFC822.SIZE`).
    pub size: u32,
    /// Conversation key (normalised root `Message-ID` / subject); empty when unknown.
    pub thread_key: String,
}

/// Maximum length of [`MessageSummary::preview`] in characters.
pub const PREVIEW_MAX_CHARS: usize = 140;

/// Metadata of one attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    /// File name (decoded, sanitised; never contains `/`).
    pub filename: String,
    /// MIME type, lowercase.
    pub content_type: String,
    /// Decoded size in bytes.
    pub size: usize,
    /// `Content-ID` for inline parts.
    pub content_id: Option<String>,
    /// Disposition is `inline`.
    pub inline: bool,
}

/// A fully parsed message (output of `tailbox-mime`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ParsedMessage {
    /// `Message-ID` without angle brackets.
    pub message_id: Option<String>,
    /// `In-Reply-To` ids without angle brackets.
    pub in_reply_to: Vec<String>,
    /// `References` ids without angle brackets.
    pub references: Vec<String>,
    /// `From`.
    pub from: Option<Address>,
    /// `Reply-To`.
    pub reply_to: Vec<Address>,
    /// `To`.
    pub to: Vec<Address>,
    /// `Cc`.
    pub cc: Vec<Address>,
    /// `Bcc`.
    pub bcc: Vec<Address>,
    /// Decoded subject.
    pub subject: String,
    /// `Date`.
    pub date: Option<Timestamp>,
    /// Priority header.
    pub priority: Priority,
    /// Best plain text (from `text/plain`, else converted HTML).
    pub text: String,
    /// Raw HTML part, if any (unsanitised).
    pub html: Option<String>,
    /// Attachments (including inline parts).
    pub attachments: Vec<AttachmentMeta>,
}

/// A message being composed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Draft {
    /// Sender.
    pub from: Address,
    /// To.
    pub to: Vec<Address>,
    /// Cc.
    pub cc: Vec<Address>,
    /// Bcc (never written to headers by the builder).
    pub bcc: Vec<Address>,
    /// Subject.
    pub subject: String,
    /// Plain-text body (written as `format=flowed`).
    pub body: String,
    /// Optional HTML alternative.
    pub html: Option<String>,
    /// `In-Reply-To` id (no angle brackets).
    pub in_reply_to: Option<String>,
    /// `References` ids (no angle brackets).
    pub references: Vec<String>,
    /// Priority.
    pub priority: Priority,
    /// Add `Disposition-Notification-To`.
    pub request_read_receipt: bool,
    /// Attachments.
    pub attachments: Vec<DraftAttachment>,
}

/// An attachment of a [`Draft`] with its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftAttachment {
    /// File name.
    pub filename: String,
    /// MIME type.
    pub content_type: String,
    /// Content.
    pub data: Vec<u8>,
}

#[cfg(test)]
mod flag_name_tests {
    use super::Flags;

    #[test]
    fn imap_names_round_trip() {
        let all = Flags::SEEN
            | Flags::ANSWERED
            | Flags::FLAGGED
            | Flags::DELETED
            | Flags::DRAFT
            | Flags::JUNK
            | Flags::NOT_JUNK;
        let names = all.to_imap();
        assert_eq!(names.len(), 7);
        let back = names
            .iter()
            .filter_map(|n| Flags::from_imap(n))
            .fold(Flags::EMPTY, Flags::with);
        assert_eq!(back, all);
        assert_eq!(Flags::from_imap("$NotJunk"), Some(Flags::NOT_JUNK));
        assert_eq!(Flags::from_imap("NonJunk"), Some(Flags::NOT_JUNK));
        assert_eq!(Flags::from_imap("$Phishing"), None);
    }
}
