//! The data model of [`AppState`]: everything the UI may read.

use crate::{
    Account, AccountId, Draft, FeatureFlags, MessageId, MessageSummary, OpId, ParsedMessage,
    PendingOp, SearchQuery, Timestamp,
};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use super::optimistic::Original;

/// Which folder view the message list shows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum View {
    /// The inboxes of all accounts merged, newest first.
    #[default]
    Unified,
    /// One folder of one account.
    Mailbox {
        /// Owning account.
        account: AccountId,
        /// Full IMAP path.
        path: String,
    },
}

impl View {
    /// Shorthand for [`View::Mailbox`].
    pub fn mailbox(account: AccountId, path: impl Into<String>) -> Self {
        Self::Mailbox {
            account,
            path: path.into(),
        }
    }
}

/// What is selected in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
    /// The folder view being shown.
    pub view: View,
    /// The message open in the reader pane, if exactly one is selected.
    pub message: Option<MessageId>,
    /// Several selected messages (bulk actions); empty unless two or more are selected.
    pub multi: Vec<MessageId>,
    /// The row a Shift+click range starts from: the last row selected by a plain or Ctrl+click.
    /// Cleared when the row disappears or the selection is reset.
    pub anchor: Option<MessageId>,
}

/// The rows of one [`View`].
///
/// Invariant: `items` is sorted newest first (ties broken by descending [`MessageId`]) and
/// contains no duplicate ids.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageList {
    /// Rows, newest first.
    pub items: Vec<MessageSummary>,
    /// A page from the local cache is being read for this view.
    pub loading: bool,
    /// The oldest cached message of the view is already in `items`.
    pub end_reached: bool,
    /// The first page was requested from the local cache. Until then sync events do not add
    /// rows (the page will contain them); afterwards they add rows inside the loaded window
    /// (or newer) only, so paging further never skips cached rows.
    pub paged: bool,
}

/// Total order of the message list: newest first, then descending id.
pub(super) fn row_order(a: &MessageSummary, b: &MessageSummary) -> Ordering {
    b.date.cmp(&a.date).then_with(|| b.id.cmp(&a.id))
}

impl MessageList {
    /// Index of the row with this id.
    pub fn position(&self, id: &MessageId) -> Option<usize> {
        self.items.iter().position(|m| &m.id == id)
    }

    /// Keep only the rows a sync event may add: none before the first page is requested,
    /// everything once the list is complete (or while the first page is still on its way),
    /// otherwise rows that sort before (or at) the oldest loaded row.
    pub(super) fn window(&self, incoming: &mut Vec<MessageSummary>) {
        if !self.paged {
            incoming.clear();
            return;
        }
        if self.end_reached {
            return;
        }
        if let Some(oldest) = self.items.last() {
            incoming.retain(|m| row_order(m, oldest) != Ordering::Greater);
        }
    }

    /// Insert or replace rows, keeping the list sorted and free of duplicates.
    pub(super) fn merge(&mut self, mut incoming: Vec<MessageSummary>) {
        // Later entries win over earlier ones with the same id.
        incoming.reverse();
        let mut seen = HashSet::new();
        incoming.retain(|m| seen.insert(m.id.clone()));
        self.items.retain(|m| !seen.contains(&m.id));
        self.items.extend(incoming);
        self.items.sort_by(row_order);
    }
}

/// State of the reading pane.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Reader {
    /// Nothing open.
    #[default]
    None,
    /// The body of this message is being fetched.
    Loading(MessageId),
    /// The message is parsed and ready to render.
    Loaded {
        /// Message shown.
        id: MessageId,
        /// Parsed content (shared so state snapshots stay cheap).
        parsed: Arc<ParsedMessage>,
    },
    /// Fetching or parsing failed.
    Failed {
        /// Message that failed.
        id: MessageId,
        /// Human-readable reason.
        error: String,
    },
}

/// Progress of a search.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SearchState {
    /// No search active.
    #[default]
    Idle,
    /// A query is running; `results` may still hold the previous query's hits.
    Searching,
    /// `results` belong to `text`.
    Done,
    /// The index reported an error.
    Failed(String),
}

/// The search box and its results.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Search {
    /// Text as typed (trimmed).
    pub text: String,
    /// `text` parsed by [`parse_query`](crate::parse_query).
    pub query: SearchQuery,
    /// Hits, best first.
    pub results: Vec<MessageId>,
    /// Display data of the hits (arrives just after `results`; may lag behind or miss ids).
    pub summaries: Vec<MessageSummary>,
    /// Progress.
    pub state: SearchState,
}

/// Identifier of a [`Toast`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ToastId(pub u64);

/// A transient message at the bottom of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    /// Unique id (use with `Action::DismissToast`).
    pub id: ToastId,
    /// `Some` for an undo toast: show an "Undo" button that sends `Action::Undo(op_id)`.
    pub op_id: Option<OpId>,
    /// Text to show.
    pub text: String,
    /// The toast disappears at the first `Tick` at or after this instant.
    pub expires_at: Timestamp,
}

/// Lifecycle of a [`TrackedOp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpPhase {
    /// Inside the undo window: nothing has reached the server and `Undo` is possible.
    Undoable,
    /// Handed to the runtime (`Effect::ExecuteOp`); waiting for success or failure.
    Executing,
}

/// A [`PendingOp`] together with what the reducer needs to revert it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedOp {
    /// The persisted part.
    pub op: PendingOp,
    /// Where in its lifecycle the op is.
    pub phase: OpPhase,
    /// Snapshots of the rows before the optimistic change.
    pub(super) originals: Vec<Original>,
}

/// Reachability of one account's servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Connectivity {
    /// Connected or assumed reachable.
    #[default]
    Online,
    /// Unreachable; the runtime retries with backoff.
    Offline,
}

/// Progress of the initial full-text indexing of one account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexProgress {
    /// Messages indexed so far.
    pub done: u64,
    /// Messages to index in total.
    pub total: u64,
}

/// Identifier of a message being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SendId(pub u64);

/// Delivery state of an [`OutboxEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendStatus {
    /// Handed to the runtime.
    Sending,
    /// Delivery failed; the draft is kept for `RetrySend` or `DiscardSend`.
    Failed(String),
}

/// A message that is being sent or could not be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    /// Unique id.
    pub id: SendId,
    /// The message.
    pub draft: Arc<Draft>,
    /// Delivery state.
    pub status: SendStatus,
}

/// The whole application state. Read it freely; change it only through
/// [`reduce`](super::reduce).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppState {
    /// Configured accounts.
    pub accounts: Vec<Account>,
    /// Current view and selected messages.
    pub selection: Selection,
    /// Rows per view. Lists of views that were visited stay cached.
    pub lists: BTreeMap<View, MessageList>,
    /// Reading pane.
    pub reader: Reader,
    /// Search box and results.
    pub search: Search,
    /// Visible toasts, oldest first.
    pub toasts: Vec<Toast>,
    /// Operations that have not completed yet, oldest first.
    pub pending_ops: Vec<TrackedOp>,
    /// Reachability per account (missing entry = online).
    pub connectivity: BTreeMap<AccountId, Connectivity>,
    /// Running initial indexes (missing entry = nothing to show).
    pub indexing: BTreeMap<AccountId, IndexProgress>,
    /// Messages being sent or failed to send.
    pub outbox: Vec<OutboxEntry>,
    /// Optional behaviours switched on by the user.
    pub settings: FeatureFlags,
    /// Latest instant the reducer has seen (from `Tick` or a timed action); used to stamp
    /// toasts created by events that carry no time of their own.
    pub now: Timestamp,
    pub(super) next_op_id: u64,
    pub(super) next_toast_id: u64,
    pub(super) next_send_id: u64,
}

impl AppState {
    /// Empty state with the given settings.
    pub fn new(settings: FeatureFlags) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    /// The list of the current view, if it was ever loaded.
    pub fn current_list(&self) -> Option<&MessageList> {
        self.lists.get(&self.selection.view)
    }

    /// The tracked op with this id.
    pub fn pending_op(&self, id: OpId) -> Option<&TrackedOp> {
        self.pending_ops.iter().find(|t| t.op.id == id)
    }

    /// True unless every known account is offline (also true when no account exists).
    pub fn is_online(&self) -> bool {
        self.accounts.is_empty()
            || self.accounts.iter().any(|a| {
                self.connectivity.get(&a.id).copied().unwrap_or_default() == Connectivity::Online
            })
    }

    pub(super) fn advance_clock(&mut self, now: Timestamp) {
        self.now = self.now.max(now);
    }

    pub(super) fn alloc_op_id(&mut self) -> OpId {
        let id = OpId(self.next_op_id);
        self.next_op_id += 1;
        id
    }

    pub(super) fn push_toast(&mut self, op_id: Option<OpId>, text: String, expires_at: Timestamp) {
        let id = ToastId(self.next_toast_id);
        self.next_toast_id += 1;
        self.toasts.push(Toast {
            id,
            op_id,
            text,
            expires_at,
        });
    }

    pub(super) fn remove_op_toast(&mut self, op: OpId) {
        self.toasts.retain(|t| t.op_id != Some(op));
    }
}
