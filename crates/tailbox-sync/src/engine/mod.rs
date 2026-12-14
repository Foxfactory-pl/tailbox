//! The sync engine of one account (DESIGN.md §2.5 steps 2–4): folder sync, header/flag/expunge
//! sync, back-fill of older headers, the resumable initial full-text index and body fetches.
//!
//! [`SyncEngine`] owns no connection logic: it is handed an already authenticated
//! [`ImapPort`] session and the server [`Capabilities`] by the account actor, and talks to
//! storage only through the core ports in [`AccountContext`] (synchronous ports, always called
//! through [`crate::context::blocking`]). Results go up to the UI as core
//! [`Action`](tailbox_core::Action)s ([`HeadersSynced`](tailbox_core::Action::HeadersSynced),
//! [`IndexProgress`](tailbox_core::Action::IndexProgress)) through the context's
//! [`EventSink`](crate::context::EventSink).
//!
//! # Folder sync ([`SyncEngine::sync_folders`])
//!
//! `LIST`, then [`assign_roles`](crate::roles::assign_roles) (account overrides, SPECIAL-USE,
//! localized name heuristic). Known folders keep their stored UIDVALIDITY / UIDNEXT /
//! HIGHESTMODSEQ; new ones start with no sync state. Folders that disappeared from the server
//! are left in the repository (the port has no way to delete them); selecting them later
//! fails with `NotFound`, which [`SyncEngine::sync_all`] skips.
//!
//! # Header sync ([`SyncEngine::sync_mailbox`])
//!
//! 1. `SELECT` gives the [`MailboxStatus`](tailbox_core::MailboxStatus); the stored
//!    [`Mailbox`](tailbox_core::Mailbox) row gives what we knew.
//! 2. **UIDVALIDITY reset**: when the stored UIDVALIDITY is known and differs, every cached row
//!    of the folder is reported as removed, `reset_mailbox` drops the rows, their index
//!    entries and the index checkpoint, and the folder continues as a first sync.
//! 3. **First sync** (no stored UIDVALIDITY): `UID SEARCH ALL`, headers for the newest
//!    `settings.initial_headers` UIDs; the older ones are remembered for back-fill.
//! 4. **Incremental sync**:
//!    - *new mail*: the UID range `stored UIDNEXT .. current UIDNEXT`, passed as an explicit
//!      UID list when it is at most [`NEW_RANGE_MAX`] wide, otherwise taken from
//!      `UID SEARCH ALL`;
//!    - *flags*: with CONDSTORE (and HIGHESTMODSEQ known on both sides) nothing is fetched
//!      when HIGHESTMODSEQ is unchanged, otherwise `CHANGEDSINCE` (plus QRESYNC `VANISHED`);
//!      without CONDSTORE every cached UID is re-fetched in chunks of `settings.flag_chunk`.
//!      Fetched flags are diffed against the cached rows; only real changes are written;
//!    - *expunges*: QRESYNC `VANISHED` when the server reports it. A `UID SEARCH ALL` diff
//!      runs without CONDSTORE, and whenever `EXISTS` differs from the number of cached
//!      UIDs after applying new and vanished messages (plus the back-fill work already
//!      known, so a folder being back-filled is not searched on every poll). The diff gives
//!      the expunged UIDs (cached but not on the server) and the back-fill work (on the
//!      server, not cached, below the new-mail range).
//! 5. Rows are stored first, then (see below) new messages are indexed, and only then the new
//!    folder state (UIDVALIDITY, UIDNEXT, HIGHESTMODSEQ) is written, so an interrupted sync
//!    simply repeats.
//! 6. One `HeadersSynced` event per call carries the new and changed rows and the removed
//!    ids. It is always sent for a first sync (so the UI stops showing "loading") and
//!    otherwise only when something changed. `new_mail` is passed through only when the event
//!    contains genuinely new UIDs of an incremental sync.
//!
//! # Back-fill ([`SyncEngine::backfill_step`])
//!
//! Header sync remembers, in memory, which server UIDs below the new-mail range are not cached
//! yet (from its `UID SEARCH ALL`). Each step fetches the newest `settings.header_batch` of
//! them for the first folder with work left and emits `HeadersSynced` with
//! `end_reached` once the folder is complete. A fresh engine relearns the work from the
//! `EXISTS` check of the next header sync.
//!
//! # Initial full index ([`SyncEngine::index_step`])
//!
//! Eligible folders: on Gmail only All Mail (it holds every message once; labels are folders);
//! elsewhere every selectable folder except Trash and Junk (unless `settings.index_trash` /
//! `settings.index_spam`), the Inbox first. Each folder has a persisted
//! [`IndexCheckpoint`](tailbox_core::IndexCheckpoint): every message with
//! `uid >= lowest_indexed_uid` is indexed. A folder is **finished** when no server UID is
//! below `lowest_indexed_uid`; the engine records that as `lowest_indexed_uid = 1` (UIDs start
//! at 1), so "finished" is decided without server traffic.
//!
//! A step works on the first unfinished folder: a missing checkpoint (or one of another
//! UIDVALIDITY) starts at the current UIDNEXT (later arrivals are indexed by header sync);
//! the newest `settings.index_batch` (50) server UIDs below the checkpoint are indexed from
//! their text parts only (`fetch_text_parts`, never the whole message), with headers from the
//! cached row or one `fetch_headers` for the batch. The text parts of the whole batch come
//! from one `BODYSTRUCTURE` command plus one part fetch per group of equally structured
//! messages, not two round trips per message. The step emits `IndexProgress` once per message
//! of the batch (skipped and expunged ones count as processed), writes the documents once,
//! moves the checkpoint to the lowest UID of the batch (or to 1 when the batch took the rest)
//! and sleeps `settings.index_throttle`. A restart redoes at most one batch, so the counter
//! can step back by up to one batch. A paused gate (metered network) makes the step return
//! [`IndexStep::Paused`] before any IMAP command. A message expunged meanwhile is left out of
//! the port's answer and skipped; any other error aborts the step before anything is written
//! and before the checkpoint moves, so a restart resumes from the last saved checkpoint.
//!
//! Header sync indexes newly arrived messages of eligible folders that already have a
//! checkpoint (only `uid >= lowest_indexed_uid`, so the two never overlap), which keeps mail
//! that arrives after the initial index searchable.

mod body;
mod folders;
mod headers;
mod index;
#[cfg(test)]
mod tests;

use crate::context::{AccountContext, blocking};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tailbox_core::{
    AccountId, BodyCache, Capabilities, ImapPort, MailRepository, MessageId, PortError, PortResult,
    SearchIndex,
};

/// Widest new-mail UID range that is fetched as an explicit UID list; a wider range (e.g.
/// after a long time offline) is resolved through `UID SEARCH ALL` instead.
pub const NEW_RANGE_MAX: u32 = 10_000;

/// Outcome of [`SyncEngine::sync_mailbox`] for one folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MailboxReport {
    /// Folder path.
    pub path: String,
    /// Messages fetched for the first time (new mail, or the first screenful).
    pub new: usize,
    /// Cached messages whose flags changed.
    pub changed: usize,
    /// Messages removed from the cache (expunged, or dropped by a UIDVALIDITY reset).
    pub removed: usize,
    /// The server changed UIDVALIDITY and the folder was re-synced from scratch.
    pub uidvalidity_reset: bool,
    /// Older messages are still missing from the cache; [`SyncEngine::backfill_step`] fetches
    /// them.
    pub needs_backfill: bool,
}

/// Outcome of [`SyncEngine::sync_all`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncReport {
    /// One report per folder synced, in sync order (Inbox first).
    pub mailboxes: Vec<MailboxReport>,
    /// Folders skipped after a non-retryable error (`NotFound`, `Permanent`).
    pub skipped: Vec<(String, PortError)>,
}

/// Outcome of one [`SyncEngine::index_step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexStep {
    /// One batch was indexed; more may follow.
    Indexed {
        /// Messages indexed so far (approximate across folders).
        done: u64,
        /// Messages to index in all eligible folders.
        total: u64,
    },
    /// The network is metered; nothing was sent. Retry after the pause gate opens.
    Paused,
    /// Every eligible folder is fully indexed.
    Done,
}

/// In-memory knowledge of the engine (lost on restart, relearned from the server).
#[derive(Debug, Default)]
struct EngineState {
    /// Back-fill work, in the order the folders were synced.
    backfill: Vec<Backfill>,
    /// Last known message count (`EXISTS`) per folder.
    exists: HashMap<String, u32>,
    /// Cached total of the initial index (sum of the eligible folders' message counts).
    index_total: Option<u64>,
    /// The final `IndexProgress { done == total }` was sent.
    index_done_reported: bool,
    /// Gmail `X-GM-MSGID`s indexed in this engine's lifetime (duplicate guard).
    gmail_seen: HashSet<u64>,
    /// Eligible folders that vanished from the server (`SELECT` said `NotFound`).
    index_skip: HashSet<String>,
}

/// Back-fill work of one folder.
#[derive(Debug)]
struct Backfill {
    /// Folder path.
    path: String,
    /// UIDVALIDITY the UIDs belong to.
    uidvalidity: u32,
    /// Uncached server UIDs, ascending.
    pending: Vec<u32>,
}

/// Folder, header, flag and index sync of one account over one IMAP session.
///
/// Methods take `&self`; the in-memory state sits behind a mutex that is never held across an
/// `.await`, so the futures are `Send`. Calls are expected to be serialized by the account
/// actor (concurrent calls are memory-safe but may duplicate work).
pub struct SyncEngine {
    ctx: AccountContext,
    imap: Arc<dyn ImapPort>,
    caps: Capabilities,
    state: Mutex<EngineState>,
}

impl std::fmt::Debug for SyncEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncEngine")
            .field("account", &self.ctx.account.id)
            .field("caps", &self.caps)
            .finish_non_exhaustive()
    }
}

impl SyncEngine {
    /// An engine for the account in `ctx` over the authenticated session `imap`, whose server
    /// advertised `caps`.
    pub fn new(ctx: AccountContext, imap: Arc<dyn ImapPort>, caps: Capabilities) -> Self {
        Self {
            ctx,
            imap,
            caps,
            state: Mutex::new(EngineState::default()),
        }
    }

    /// The server capabilities this engine was created with.
    pub fn capabilities(&self) -> Capabilities {
        self.caps
    }

    /// [`SyncEngine::sync_folders`], then [`SyncEngine::sync_mailbox`] for every selectable
    /// folder, Inbox-role folders first.
    ///
    /// A folder failing with `NotFound` or `Permanent` is skipped and listed in
    /// [`SyncReport::skipped`]; any other error (offline, transient, authentication, local
    /// storage) would fail every folder alike and aborts the whole sync.
    pub async fn sync_all(&self, new_mail: bool) -> PortResult<SyncReport> {
        let mut mailboxes = self.sync_folders().await?;
        mailboxes.sort_by_key(|m| m.role != tailbox_core::MailboxRole::Inbox);
        let mut report = SyncReport::default();
        for mb in mailboxes {
            match self.sync_mailbox(&mb.path, new_mail).await {
                Ok(r) => report.mailboxes.push(r),
                Err(e @ (PortError::NotFound(_) | PortError::Permanent(_))) => {
                    tracing::warn!(mailbox = %mb.path, error = %e, "skipping folder");
                    report.skipped.push((mb.path, e));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }

    // ------------------------------------------------------------ helpers ----

    fn account_id(&self) -> AccountId {
        self.ctx.account.id.clone()
    }

    fn message_id(&self, path: &str, uidvalidity: u32, uid: u32) -> MessageId {
        MessageId::new(self.account_id(), path, uidvalidity, uid)
    }

    fn lock(&self) -> MutexGuard<'_, EngineState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `f` against the repository on the blocking pool.
    async fn repo<T, F>(&self, f: F) -> PortResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&dyn MailRepository, &AccountId) -> PortResult<T> + Send + 'static,
    {
        let repo = Arc::clone(&self.ctx.repo);
        let account = self.account_id();
        blocking(move || f(repo.as_ref(), &account)).await
    }

    /// Run `f` against the search index on the blocking pool.
    async fn search_index<T, F>(&self, f: F) -> PortResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&dyn SearchIndex) -> PortResult<T> + Send + 'static,
    {
        let index = Arc::clone(&self.ctx.index);
        blocking(move || f(index.as_ref())).await
    }

    /// Run `f` against the body cache on the blocking pool.
    async fn body_cache<T, F>(&self, f: F) -> PortResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&dyn BodyCache) -> PortResult<T> + Send + 'static,
    {
        let cache = Arc::clone(&self.ctx.cache);
        blocking(move || f(cache.as_ref())).await
    }
}

/// `usize` → `u64` without a lossy cast.
fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}
