//! Ports: traits implemented by adapters (real) and by `testing` fakes (tests).
//!
//! Async ports use `async_trait` so they stay object-safe (`Arc<dyn ImapPort>`) and
//! their futures are `Send`. Storage ports are synchronous (SQLite is blocking);
//! async callers wrap them in `spawn_blocking`. Every port is `Send + Sync`.

use crate::search::SearchQuery;
use crate::state::SendId;
use crate::{
    AccountId, Draft, Flags, Mailbox, MailboxRole, MessageId, MessageSummary, OpId, PendingOp,
    PortResult, Timestamp,
};
use async_trait::async_trait;
use std::fmt;

/// A secret string whose `Debug` never prints the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a secret.
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    /// Reveal the value. Call only where it is handed to a protocol or the keyring.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

// ---------------------------------------------------------------- time ----

/// Source of the current time. The only place wall-clock time may be read.
pub trait Clock: Send + Sync {
    /// Current time.
    fn now(&self) -> Timestamp;
}

// -------------------------------------------------------------- secrets ----

/// What a stored secret is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// IMAP/SMTP password or app password.
    Password,
    /// `OAuth2` refresh token.
    RefreshToken,
}

/// Key of a secret: account plus kind.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretKey {
    /// Owning account id.
    pub account: crate::AccountId,
    /// Kind.
    pub kind: SecretKind,
}

/// Keyring access (Secret Service via `oo7` in production).
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// Read a secret; `Ok(None)` when absent.
    async fn get(&self, key: &SecretKey) -> PortResult<Option<Secret>>;
    /// Create or replace a secret.
    async fn set(&self, key: &SecretKey, value: Secret) -> PortResult<()>;
    /// Remove a secret (no error when absent).
    async fn delete(&self, key: &SecretKey) -> PortResult<()>;
}

/// Credentials ready to be used in IMAP/SMTP authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credentials {
    /// LOGIN / PLAIN.
    Password {
        /// User name.
        user: String,
        /// Password.
        password: Secret,
    },
    /// XOAUTH2.
    OAuth2 {
        /// User name (e-mail).
        user: String,
        /// Fresh access token.
        access_token: Secret,
    },
}

/// Produces credentials for one account, refreshing `OAuth2` tokens as needed.
#[async_trait]
pub trait AuthProvider: Send + Sync {
    /// Current valid credentials.
    async fn credentials(&self) -> PortResult<Credentials>;
    /// Drop cached credentials after the server rejected them.
    async fn invalidate(&self);
}

/// Opens URLs in the system browser (`gtk::UriLauncher` in production).
pub trait BrowserLauncher: Send + Sync {
    /// Open `url`.
    fn open(&self, url: &str) -> PortResult<()>;
}

// ----------------------------------------------------------------- imap ----

/// Server capabilities relevant to sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Capabilities {
    /// CONDSTORE.
    pub condstore: bool,
    /// QRESYNC.
    pub qresync: bool,
    /// MOVE.
    pub move_ext: bool,
    /// UIDPLUS.
    pub uidplus: bool,
    /// SPECIAL-USE.
    pub special_use: bool,
    /// IDLE.
    pub idle: bool,
    /// X-GM-EXT-1 (Gmail).
    pub gmail: bool,
}

/// A folder as listed by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMailbox {
    /// Full path.
    pub path: String,
    /// Role from SPECIAL-USE, if advertised.
    pub role: Option<MailboxRole>,
    /// `\Noselect`.
    pub selectable: bool,
}

/// State reported by `SELECT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxStatus {
    /// UIDVALIDITY.
    pub uidvalidity: u32,
    /// UIDNEXT.
    pub uidnext: u32,
    /// HIGHESTMODSEQ when CONDSTORE is available.
    pub highestmodseq: Option<u64>,
    /// Number of messages.
    pub exists: u32,
}

/// Header data fetched for one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHeader {
    /// UID.
    pub uid: u32,
    /// Flags.
    pub flags: Flags,
    /// Raw header block (parsed by `tailbox-mime`).
    pub header: Vec<u8>,
    /// `RFC822.SIZE`.
    pub size: u32,
    /// BODYSTRUCTURE says there is a real attachment.
    pub has_attachments: bool,
    /// Internal date (fallback for a missing `Date`).
    pub internal_date: Timestamp,
}

/// Changes of a mailbox since a MODSEQ (CONDSTORE / QRESYNC).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MailboxChanges {
    /// `(uid, flags)` of messages whose flags changed (or that are new).
    pub flags: Vec<(u32, Flags)>,
    /// UIDs expunged since the MODSEQ, as reported by QRESYNC `VANISHED (EARLIER)`.
    /// `None` when the server cannot report expunges; the caller then diffs UID sets.
    pub vanished: Option<Vec<u32>>,
}

/// IMAP operations used by the sync engine. One value represents one connected,
/// authenticated session; reconnection is the adapter's job.
#[async_trait]
pub trait ImapPort: Send + Sync {
    /// Capabilities of the server.
    async fn capabilities(&self) -> PortResult<Capabilities>;
    /// `LIST` all folders.
    async fn list_mailboxes(&self) -> PortResult<Vec<RemoteMailbox>>;
    /// `SELECT` a folder.
    async fn select(&self, path: &str) -> PortResult<MailboxStatus>;
    /// All UIDs of the selected folder, ascending.
    async fn list_uids(&self, path: &str) -> PortResult<Vec<u32>>;
    /// Headers for the given UIDs.
    async fn fetch_headers(&self, path: &str, uids: &[u32]) -> PortResult<Vec<RemoteHeader>>;
    /// `(uid, flags)` of messages changed since `modseq`.
    async fn fetch_flags_since(&self, path: &str, modseq: u64) -> PortResult<Vec<(u32, Flags)>>;
    /// Whole raw message.
    async fn fetch_raw(&self, path: &str, uid: u32) -> PortResult<Vec<u8>>;
    /// Only the text parts of several messages (for indexing); never attachment bytes.
    ///
    /// Returns `(uid, assembled message)` in the order of `uids` (duplicates once). UIDs the
    /// server has no message for (expunged meanwhile) are left out; any other failure fails
    /// the whole call.
    async fn fetch_text_parts(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Vec<u8>)>>;
    /// Add and remove flags on UIDs.
    async fn store_flags(
        &self,
        path: &str,
        uids: &[u32],
        add: Flags,
        remove: Flags,
    ) -> PortResult<()>;
    /// `UID MOVE` (or COPY + delete fallback) to `dest`.
    async fn move_messages(&self, path: &str, uids: &[u32], dest: &str) -> PortResult<()>;
    /// Permanently remove UIDs (`\Deleted` + `UID EXPUNGE`).
    async fn expunge(&self, path: &str, uids: &[u32]) -> PortResult<()>;
    /// `APPEND` a raw message; returns the new UID when the server reports it.
    async fn append(&self, path: &str, flags: Flags, raw: &[u8]) -> PortResult<Option<u32>>;

    /// `(uid, flags)` of the given UIDs (`UID FETCH set (FLAGS)`): the chunked fallback for
    /// servers without CONDSTORE. Missing UIDs are skipped.
    ///
    /// The default uses [`ImapPort::fetch_headers`]; adapters override it with a flags-only fetch.
    async fn fetch_flags(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Flags)>> {
        Ok(self
            .fetch_headers(path, uids)
            .await?
            .into_iter()
            .map(|h| (h.uid, h.flags))
            .collect())
    }

    /// Flag changes and (with QRESYNC) expunges since `modseq`.
    ///
    /// The default asks [`ImapPort::fetch_flags_since`] and reports `vanished: None`;
    /// adapters for QRESYNC servers override it with
    /// `UID FETCH 1:* (FLAGS) (CHANGEDSINCE modseq VANISHED)`.
    async fn fetch_changes_since(&self, path: &str, modseq: u64) -> PortResult<MailboxChanges> {
        Ok(MailboxChanges {
            flags: self.fetch_flags_since(path, modseq).await?,
            vanished: None,
        })
    }

    /// Gmail only (`X-GM-EXT-1`): `(uid, X-GM-MSGID)` pairs for the given UIDs.
    ///
    /// The default fails with [`PortError::Permanent`] for servers without the extension.
    ///
    /// [`PortError::Permanent`]: crate::PortError::Permanent
    async fn gmail_message_ids(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, u64)>> {
        let _ = (path, uids);
        Err(crate::PortError::Permanent(
            "X-GM-EXT-1 not supported".into(),
        ))
    }

    /// Gmail only (`X-GM-EXT-1`): remove labels such as `\Inbox` (`-X-GM-LABELS`).
    /// Removing `\Inbox` from a message in INBOX archives it.
    ///
    /// The default fails with [`PortError::Permanent`] for servers without the extension.
    ///
    /// [`PortError::Permanent`]: crate::PortError::Permanent
    async fn gmail_remove_labels(
        &self,
        path: &str,
        uids: &[u32],
        labels: &[String],
    ) -> PortResult<()> {
        let _ = (path, uids, labels);
        Err(crate::PortError::Permanent(
            "X-GM-EXT-1 not supported".into(),
        ))
    }
}

// ----------------------------------------------------------------- smtp ----

/// SMTP envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    /// `MAIL FROM`.
    pub from: String,
    /// `RCPT TO` (To + Cc + Bcc).
    pub recipients: Vec<String>,
}

/// Outgoing mail.
#[async_trait]
pub trait SmtpPort: Send + Sync {
    /// Send the raw RFC 5322 message with the given envelope.
    async fn send(&self, envelope: &Envelope, raw: &[u8]) -> PortResult<()>;
}

// -------------------------------------------------------------- storage ----

/// Sync checkpoint of the initial full index for one mailbox: everything with
/// `uid >= lowest_indexed_uid` is indexed (resumes newest to oldest).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexCheckpoint {
    /// Lowest UID indexed so far (`u32::MAX` = nothing yet).
    pub lowest_indexed_uid: u32,
    /// UIDVALIDITY the checkpoint belongs to.
    pub uidvalidity: u32,
}

/// Persistent header cache, sync state and operation queue.
///
/// Message lists are ordered newest first (`date` descending, then UID descending).
pub trait MailRepository: Send + Sync {
    /// Insert or replace folders (keyed by account + path).
    fn upsert_mailboxes(&self, mailboxes: &[Mailbox]) -> PortResult<()>;
    /// Folders of an account, ordered by path.
    fn mailboxes(&self, account: &crate::AccountId) -> PortResult<Vec<Mailbox>>;
    /// Insert or replace message summaries.
    fn upsert_messages(&self, messages: &[MessageSummary]) -> PortResult<()>;
    /// One page of a folder.
    fn messages(
        &self,
        account: &crate::AccountId,
        mailbox: &str,
        limit: u32,
        offset: u32,
    ) -> PortResult<Vec<MessageSummary>>;
    /// One page of the unified inbox (all accounts' `Inbox`-role folders).
    fn unified_inbox(&self, limit: u32, offset: u32) -> PortResult<Vec<MessageSummary>>;
    /// Fetch summaries by id (missing ids are skipped; order of `ids` is kept).
    fn get_messages(&self, ids: &[MessageId]) -> PortResult<Vec<MessageSummary>>;
    /// UIDs known for a folder (for expunge detection), ascending.
    fn uids(&self, account: &crate::AccountId, mailbox: &str) -> PortResult<Vec<u32>>;
    /// Add/remove flags locally.
    fn update_flags(&self, ids: &[MessageId], add: Flags, remove: Flags) -> PortResult<()>;
    /// Remove messages (also from the search index).
    fn delete_messages(&self, ids: &[MessageId]) -> PortResult<()>;
    /// Drop all messages of a folder (UIDVALIDITY changed), the index entries and the checkpoint.
    fn reset_mailbox(&self, account: &crate::AccountId, mailbox: &str) -> PortResult<()>;
    /// Unread count per `(account, mailbox)`.
    fn unread_counts(&self) -> PortResult<Vec<(crate::AccountId, String, u32)>>;
    /// Read the index checkpoint of a folder.
    fn checkpoint(
        &self,
        account: &crate::AccountId,
        mailbox: &str,
    ) -> PortResult<Option<IndexCheckpoint>>;
    /// Write the index checkpoint of a folder.
    fn set_checkpoint(
        &self,
        account: &crate::AccountId,
        mailbox: &str,
        cp: IndexCheckpoint,
    ) -> PortResult<()>;
    /// Persist a pending operation (insert or replace by id).
    fn save_op(&self, op: &PendingOp) -> PortResult<()>;
    /// All pending operations, oldest first.
    fn pending_ops(&self) -> PortResult<Vec<PendingOp>>;
    /// Remove an operation (executed or undone).
    fn remove_op(&self, id: OpId) -> PortResult<()>;
    /// Next unused operation id.
    fn next_op_id(&self) -> PortResult<OpId>;
}

/// Everything the full-text index stores about one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDoc {
    /// Message key.
    pub id: MessageId,
    /// Sender (name and address).
    pub from: String,
    /// Recipients (names and addresses).
    pub to: String,
    /// Subject.
    pub subject: String,
    /// Body text (not stored, only indexed).
    pub body: String,
    /// Attachment file names, space separated.
    pub attachment_names: String,
    /// Message date (for `before:` / `after:`).
    pub date: Timestamp,
    /// Has attachments (for `has:attachment`).
    pub has_attachments: bool,
}

/// Full-text index over all mail. Contentless: bodies are indexed, never stored.
pub trait SearchIndex: Send + Sync {
    /// Add or replace a document.
    fn index(&self, doc: &IndexDoc) -> PortResult<()>;
    /// Remove a document (no error when absent).
    fn remove(&self, id: &MessageId) -> PortResult<()>;
    /// Execute a query; best matches first (BM25, then newest), at most `limit` hits.
    ///
    /// Implementations may rank only the newest N matches of a very broad query (the
    /// `SQLite` store ranks the newest 5000) to keep latency within budget.
    fn search(&self, query: &SearchQuery, limit: u32) -> PortResult<Vec<MessageId>>;
}

/// Content-addressed, size-capped cache of raw messages.
pub trait BodyCache: Send + Sync {
    /// Cached raw message; counts as a use for LRU purposes.
    fn get(&self, id: &MessageId) -> PortResult<Option<Vec<u8>>>;
    /// Store a raw message, evicting least recently used entries above the cap.
    fn put(&self, id: &MessageId, raw: &[u8]) -> PortResult<()>;
    /// Remove a message from the cache.
    fn remove(&self, id: &MessageId) -> PortResult<()>;
    /// Current total size in bytes.
    fn size_bytes(&self) -> PortResult<u64>;
}

/// A message in the outbox: waiting for SMTP, or (when [`OutboxItem::sent_copy`] is set) sent
/// and waiting for its copy to be appended to the Sent folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxItem {
    /// Correlation id from `Effect::Send`.
    pub id: SendId,
    /// Sending account.
    pub account: AccountId,
    /// The message.
    pub draft: Draft,
    /// Failed delivery (or `APPEND`) attempts so far.
    pub attempts: u32,
    /// Raw message already delivered over SMTP whose `APPEND` to Sent is still to be done.
    /// `None` while the mail itself is unsent.
    pub sent_copy: Option<Vec<u8>>,
}

/// Durable storage of [`OutboxItem`]s (DESIGN.md §2.5 step 6). Synchronous like the other
/// storage ports.
pub trait OutboxStore: Send + Sync + fmt::Debug {
    /// Insert or replace an item (by id).
    fn save(&self, item: &OutboxItem) -> PortResult<()>;
    /// Items of an account, ordered by id.
    fn load(&self, account: &AccountId) -> PortResult<Vec<OutboxItem>>;
    /// Remove an item (no error when absent).
    fn remove(&self, id: SendId) -> PortResult<()>;
}
