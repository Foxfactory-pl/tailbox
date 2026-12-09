//! [`Action`] (input of the reducer) and [`Effect`] (output).

use super::model::{Connectivity, SendId, ToastId, View};
use crate::{
    Account, AccountId, Draft, FeatureFlags, MessageId, MessageSummary, OpId, OpKind,
    ParsedMessage, PendingOp, SearchQuery, Timestamp,
};

/// Everything that can happen to the application: user intents and runtime events.
///
/// Time never comes from a clock inside the reducer; it travels in `now` fields and `Tick`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    // ---- user intents -------------------------------------------------------------------------
    /// Show another folder view. Unknown accounts are ignored. Clears the selection and the
    /// search, and requests a sync.
    SelectView(View),
    /// Ask for a sync of the current view.
    Refresh,
    /// Open one message in the reader (`None` closes it). Starts fetching its body.
    SelectMessage(Option<MessageId>),
    /// Select several messages for a bulk action (one id behaves like `SelectMessage`, none
    /// clears the selection). `anchor` is the row later range selections start from.
    SelectMessages {
        /// The messages to select.
        ids: Vec<MessageId>,
        /// The range anchor to remember.
        anchor: Option<MessageId>,
    },
    /// The user scrolled to the end of the list: ask for older messages.
    LoadMore,
    /// Delete, archive, mark, star ... messages. Applied optimistically and undoable for
    /// [`UNDO_WINDOW_MS`](crate::UNDO_WINDOW_MS). Targets of several accounts become one op per account.
    Op {
        /// What to do.
        kind: OpKind,
        /// Messages to apply it to.
        targets: Vec<MessageId>,
        /// The current time, used to compute the end of the undo window.
        now: Timestamp,
    },
    /// Revert an operation that is still inside its undo window.
    Undo(OpId),
    /// Close a toast. Dismissing an undo toast commits the operation immediately.
    DismissToast(ToastId),
    /// Search for text (debounce in the UI). Empty text clears the search.
    Search(String),
    /// Leave search mode.
    ClearSearch,
    /// Send a message.
    Send(Box<Draft>),
    /// Try again to send a message that failed.
    RetrySend(SendId),
    /// Give up on a message that failed to send.
    DiscardSend(SendId),
    /// Replace the optional-feature switches (persisted).
    SetFeatures(FeatureFlags),
    /// Time passes: expire toasts and release operations whose undo window has elapsed.
    /// The UI sends it about once a second while toasts or ops exist.
    Tick(Timestamp),

    // ---- runtime events -----------------------------------------------------------------------
    /// The account list was (re)loaded from the configuration.
    AccountsLoaded(Vec<Account>),
    /// Operations persisted by a previous run, and the first free op id. They are shown as
    /// already executing (no undo) and their effect is hidden from the lists.
    RestoreOps {
        /// Persisted queue.
        ops: Vec<PendingOp>,
        /// Smallest id the runtime has not used yet.
        next_op_id: u64,
    },
    /// Header sync of one mailbox produced new data.
    HeadersSynced {
        /// Account synced.
        account: AccountId,
        /// Mailbox path synced.
        mailbox: String,
        /// New or changed rows.
        messages: Vec<MessageSummary>,
        /// Messages that no longer exist on the server.
        removed: Vec<MessageId>,
        /// The oldest message of the mailbox is now cached. Informational only: whether a
        /// list shows everything is decided by [`Action::PageLoaded`], because the cache can
        /// hold rows the list has not loaded yet (for example after a restart).
        end_reached: bool,
        /// The messages are fresh arrivals (push/poll), not back-fill; may raise a notification.
        new_mail: bool,
    },
    /// A page of a view read from the local cache, answering [`Effect::LoadMore`].
    PageLoaded {
        /// The view that asked.
        view: View,
        /// Rows, newest first.
        messages: Vec<MessageSummary>,
        /// The cache has no older rows for this view.
        end_reached: bool,
    },
    /// A sync failed.
    SyncFailed {
        /// Account affected.
        account: AccountId,
        /// Reason.
        error: String,
    },
    /// A body was fetched and parsed.
    BodyFetched(MessageId, Box<ParsedMessage>),
    /// A body could not be fetched or parsed.
    BodyFailed(MessageId, String),
    /// Hits of a search.
    SearchResults {
        /// The query text they answer.
        text: String,
        /// Matching messages, best first.
        ids: Vec<MessageId>,
    },
    /// Display data of the hits of a search (follows `SearchResults`).
    SearchSummaries {
        /// The query text they answer.
        text: String,
        /// Summaries of the hits, any order.
        messages: Vec<MessageSummary>,
    },
    /// A search failed.
    SearchFailed {
        /// The query text it answered.
        text: String,
        /// Reason.
        error: String,
    },
    /// The server executed the operation.
    OpSucceeded(OpId),
    /// The server could not execute the operation.
    OpFailed {
        /// Operation.
        op: OpId,
        /// `true` while the runtime will try again (offline, timeout); `false` gives up.
        retryable: bool,
        /// Reason.
        error: String,
    },
    /// An account went online or offline.
    ConnectivityChanged {
        /// Account affected.
        account: AccountId,
        /// New state.
        state: Connectivity,
    },
    /// Progress of the initial index of one account.
    IndexProgress {
        /// Account affected.
        account: AccountId,
        /// Messages indexed.
        done: u64,
        /// Messages to index.
        total: u64,
    },
    /// A message was sent.
    SendFinished(SendId),
    /// A message could not be sent.
    SendFailed {
        /// Message.
        id: SendId,
        /// Reason.
        error: String,
    },
}

/// Work for the runtime. The reducer only describes it; the effect runner performs it and
/// reports back with runtime-event [`Action`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Sync the headers of an account (coalesce duplicates).
    Sync(AccountId),
    /// Read the next page of a view from the local cache; answer with
    /// [`Action::PageLoaded`].
    LoadMore {
        /// View to page.
        view: View,
        /// Rows older than this (the date of the last row); `None` for the first page.
        before: Option<Timestamp>,
    },
    /// Fetch and parse a message body; answer with `BodyFetched` or `BodyFailed`.
    FetchBody(MessageId),
    /// Persist the op in the queue and schedule it for `not_before`. Nothing may reach the
    /// server before `ExecuteOp`.
    EnqueueOp(PendingOp),
    /// Remove the op from the queue; it was undone or failed for good.
    CancelOp(OpId),
    /// The undo window is over: run the op now. Answer with `OpSucceeded` or `OpFailed`.
    ExecuteOp(OpId),
    /// Deliver a message; answer with `SendFinished` or `SendFailed`.
    Send {
        /// Correlation id.
        id: SendId,
        /// The message.
        draft: Box<Draft>,
    },
    /// Save an unfinished message to the account's Drafts folder (IMAP `APPEND` with `\\Draft`).
    /// Fire and forget: nothing is answered, a failure is only logged.
    SaveDraft {
        /// Account whose Drafts folder receives the message.
        account: AccountId,
        /// The message as far as it is written.
        draft: Box<Draft>,
    },
    /// Run a search; answer with `SearchResults` or `SearchFailed` carrying the same `text`.
    RunSearch {
        /// Parsed query.
        query: SearchQuery,
        /// The text it was parsed from.
        text: String,
    },
    /// Raise a desktop notification with this text.
    Notify(String),
    /// Unread messages that just arrived in an Inbox. The UI decides whether and how to
    /// notify (window focus is not part of the core state).
    NewMail(Vec<MessageSummary>),
    /// Write the feature switches to the configuration file.
    PersistSettings(FeatureFlags),
    /// A failure that deserves more than a toast (e.g. a message could not be sent).
    ShowError(String),
}
