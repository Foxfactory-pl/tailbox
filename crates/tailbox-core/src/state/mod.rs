//! The pure heart of Tailbox: [`AppState`], [`Action`], [`Effect`] and [`reduce`].
//!
//! # Data flow
//!
//! ```text
//!  widgets ──intent──► Action ──► reduce(&mut AppState, Action) ──► Vec<Effect> ──► runtime
//!     ▲                                  │                                            │
//!     └────── read AppState ◄────────────┘        runtime events become Actions ◄─────┘
//! ```
//!
//! * The UI **reads** [`AppState`] (all fields are public) and **never mutates** it.
//! * Every change goes through [`reduce`], which is a plain function: no IO, no clock, no
//!   async, no randomness. Equal state and action always give equal results.
//! * Time arrives inside actions (`Action::Op { now, .. }` and `Action::Tick`). The state
//!   remembers the latest instant in [`AppState::now`].
//! * Identifiers of operations, toasts and outgoing messages are allocated by the reducer from
//!   counters in the state, so the runtime does not have to supply them.
//! * [`Effect`]s describe work for the runtime (fetch a body, sync an account, execute an op).
//!   The runtime answers with *event* actions such as `BodyFetched` or `OpSucceeded`.
//!
//! `reduce` takes `&mut AppState` rather than returning a new state: the state holds large
//! lists, and mutating in place keeps the UI thread cheap. Clone the state for a snapshot.
//!
//! # Optimistic operations and undo (DESIGN.md §2.5 step 5)
//!
//! `Action::Op` changes the visible lists at once (rows disappear for delete, archive, spam and
//! not-spam; flags change for read and star), records a [`TrackedOp`] holding the originals,
//! shows an undo [`Toast`] and emits `Effect::EnqueueOp`. Then:
//!
//! * `Action::Undo(id)` before the window ends restores the rows (in sorted position, with
//!   their flags), removes the toast and the op and emits `Effect::CancelOp`.
//! * `Action::Tick(now)` with `now >= not_before` moves the op to [`OpPhase::Executing`],
//!   drops the toast and emits `Effect::ExecuteOp`. Dismissing the toast commits early.
//! * Only one action's toasts are shown: a step that pushes a toast (a new action, an error, a
//!   sent message) removes the toasts of earlier steps instead of queueing behind them. A
//!   replaced undo toast commits its op like a dismissal, so only the latest action can be
//!   undone; the toasts of one multi-account action stay together.
//! * `OpSucceeded` forgets the op. `OpFailed { retryable: true }` keeps it (attempts + 1; the
//!   runtime does the backoff). A permanent failure reverts the rows, shows an error toast and
//!   emits `Effect::CancelOp`.
//! * Header syncs that arrive while ops are pending are filtered, so a deleted row does not
//!   flicker back and a starred row keeps its star until the server confirms.
//!
//! Selecting a message that is deleted stays closed after undo; the UI decides what to select
//! next. Undoing two overlapping flag ops on the same message in a different order than they
//! were made can leave the bit of the older op in the state it had before the newer op.
//!
//! # Example
//!
//! Delete a message, then undo within the window.
//!
//! ```
//! use tailbox_core::state::{reduce, Action, AppState, Effect};
//! use tailbox_core::{
//!     Account, AccountId, AuthKind, Flags, MessageId, MessageSummary, OpKind, Security, ServerCfg,
//!     Timestamp, UNDO_WINDOW_MS,
//! };
//!
//! let server = ServerCfg { host: "mail.example".into(), port: 993, security: Security::Tls };
//! let account = Account {
//!     id: AccountId::new("a"),
//!     display_name: "Work".into(),
//!     email: "me@example.org".into(),
//!     imap: server.clone(),
//!     smtp: server,
//!     auth: AuthKind::Password,
//!     special_folders: vec![],
//! };
//! let id = MessageId::new(AccountId::new("a"), "INBOX", 1, 7);
//! let row = MessageSummary {
//!     id: id.clone(),
//!     from: None,
//!     to: vec![],
//!     subject: "Hello".into(),
//!     date: Timestamp::from_secs(100),
//!     flags: Flags::EMPTY,
//!     preview: String::new(),
//!     has_attachments: false,
//!     size: 0,
//!     thread_key: String::new(),
//! };
//!
//! let mut state = AppState::default();
//! reduce(&mut state, Action::AccountsLoaded(vec![account]));
//! reduce(&mut state, Action::HeadersSynced {
//!     account: AccountId::new("a"),
//!     mailbox: "INBOX".into(),
//!     messages: vec![row],
//!     removed: vec![],
//!     end_reached: true,
//!     new_mail: false,
//! });
//! assert_eq!(state.current_list().unwrap().items.len(), 1);
//!
//! // Delete: the row vanishes at once, an undo toast appears, the runtime is told to enqueue.
//! let now = Timestamp::from_secs(1000);
//! let fx = reduce(&mut state, Action::Op { kind: OpKind::Delete, targets: vec![id.clone()], now });
//! assert!(state.current_list().unwrap().items.is_empty());
//! let Effect::EnqueueOp(op) = &fx[0] else { panic!("expected EnqueueOp") };
//! assert_eq!(op.not_before, now.plus_millis(UNDO_WINDOW_MS));
//! assert_eq!(state.toasts[0].text, "Moved to Trash");
//!
//! // Undo: the row is back, the toast is gone and the queued op is cancelled.
//! let fx = reduce(&mut state, Action::Undo(op.id));
//! assert_eq!(state.current_list().unwrap().items[0].id, id);
//! assert!(state.toasts.is_empty() && state.pending_ops.is_empty());
//! assert_eq!(fx, vec![Effect::CancelOp(op.id)]);
//! ```

mod action;
mod model;
mod optimistic;
#[cfg(test)]
mod tests;

use crate::ParsedMessage;
pub use action::{Action, Effect};
pub use model::{
    AppState, Connectivity, IndexProgress, MessageList, OpPhase, OutboxEntry, Reader, Search,
    SearchState, Selection, SendId, SendStatus, Toast, ToastId, TrackedOp, View,
};

use crate::{
    Account, AccountId, Draft, FeatureFlags, Flags, MessageId, MessageSummary, OpId, OpKind,
    PendingOp, Timestamp, UNDO_WINDOW_MS, parse_query,
};
use optimistic::Overlay;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

/// How long informational and error toasts stay visible.
pub const TOAST_MS: i64 = 6_000;

/// Apply `action` to `state` and return the work the runtime has to do.
///
/// Pure and deterministic; see the [module documentation](self) for the data flow.
pub fn reduce(state: &mut AppState, action: Action) -> Vec<Effect> {
    let mut fx = Vec::new();
    let first_new_toast = state.next_toast_id;
    match action {
        Action::SelectView(view) => select_view(state, &view, &mut fx),
        Action::Refresh => {
            let view = state.selection.view.clone();
            sync_view(state, &view, &mut fx);
        }
        Action::SelectMessage(id) => select_message(state, id, &mut fx),
        Action::SelectMessages { ids, anchor } => select_messages(state, ids, anchor, &mut fx),
        Action::LoadMore => load_more(state, &mut fx),
        Action::Op { kind, targets, now } => user_op(state, &kind, targets, now, &mut fx),
        Action::Undo(id) => undo(state, id, &mut fx),
        Action::DismissToast(id) => dismiss_toast(state, id, &mut fx),
        Action::Search(text) => search(state, &text, &mut fx),
        Action::ClearSearch => state.search = Search::default(),
        Action::Send(draft) => send(state, *draft, &mut fx),
        Action::RetrySend(id) => retry_send(state, id, &mut fx),
        Action::DiscardSend(id) => {
            state
                .outbox
                .retain(|e| !(e.id == id && matches!(e.status, SendStatus::Failed(_))));
        }
        Action::SetFeatures(flags) => set_features(state, flags, &mut fx),
        Action::Tick(now) => tick(state, now, &mut fx),
        Action::AccountsLoaded(accounts) => accounts_loaded(state, accounts, &mut fx),
        Action::RestoreOps { ops, next_op_id } => restore_ops(state, ops, next_op_id),
        Action::HeadersSynced {
            account,
            mailbox,
            messages,
            removed,
            end_reached: _,
            new_mail,
        } => {
            headers_synced(
                state, &account, &mailbox, messages, &removed, new_mail, &mut fx,
            );
        }
        Action::PageLoaded {
            view,
            messages,
            end_reached,
        } => page_loaded(state, &view, messages, end_reached),
        Action::SyncFailed { account, error } => sync_failed(state, &account, &error),
        Action::BodyFetched(id, parsed) => body_loaded(state, id, Ok(*parsed)),
        Action::BodyFailed(id, error) => body_loaded(state, id, Err(error)),
        Action::SearchResults { text, ids } => search_results(state, &text, ids),
        Action::SearchSummaries { text, messages } => {
            if state.search.text == text {
                state.search.summaries = messages;
            }
        }
        Action::SearchFailed { text, error } => search_failed(state, &text, error),
        Action::OpSucceeded(id) => {
            state.pending_ops.retain(|t| t.op.id != id);
            state.remove_op_toast(id);
        }
        Action::OpFailed {
            op,
            retryable,
            error,
        } => op_failed(state, op, retryable, &error, &mut fx),
        Action::ConnectivityChanged {
            account,
            state: conn,
        } => connectivity(state, account, conn, &mut fx),
        Action::IndexProgress {
            account,
            done,
            total,
        } => index_progress(state, account, done, total),
        Action::SendFinished(id) => send_finished(state, id),
        Action::SendFailed { id, error } => send_failed(state, id, error, &mut fx),
    }
    replace_old_toasts(state, first_new_toast, &mut fx);
    fx
}

/// One toast at a time: when this reduce step pushed toasts (ids from `first_new`), every toast
/// from earlier steps goes. A replaced undo toast commits its op at once (toast gone = op
/// committed, as for [`dismiss_toast`]), so only the newest action stays undoable. Toasts pushed
/// in the same step (one per account of a multi-account op) stay together.
fn replace_old_toasts(state: &mut AppState, first_new: u64, fx: &mut Vec<Effect>) {
    if state.next_toast_id == first_new {
        return;
    }
    let (new, old): (Vec<Toast>, Vec<Toast>) = std::mem::take(&mut state.toasts)
        .into_iter()
        .partition(|t| t.id.0 >= first_new);
    state.toasts = new;
    for op in old.into_iter().filter_map(|t| t.op_id) {
        release_op(state, op, fx);
    }
}

// ---- helpers --------------------------------------------------------------------------------

/// Path of the inbox of `account` (SPECIAL-USE override or `INBOX`).
fn inbox_path(account: &Account) -> &str {
    account
        .special_folders
        .iter()
        .find(|(role, _)| *role == crate::MailboxRole::Inbox)
        .map_or("INBOX", |(_, path)| path.as_str())
}

fn is_inbox(account: &Account, path: &str) -> bool {
    path == inbox_path(account)
}

fn view_known(state: &AppState, view: &View) -> bool {
    match view {
        View::Unified => true,
        View::Mailbox { account, .. } => state.accounts.iter().any(|a| &a.id == account),
    }
}

/// Create the list of `view` if needed and mark it loading when there is nothing to show yet.
/// Make sure the list of `view` exists and its first page from the local cache is requested.
fn ensure_list(state: &mut AppState, view: &View, fx: &mut Vec<Effect>) {
    let list = state.lists.entry(view.clone()).or_default();
    if !list.paged {
        list.paged = true;
        list.loading = true;
        fx.push(Effect::LoadMore {
            view: view.clone(),
            before: None,
        });
    }
}

fn sync_view(state: &AppState, view: &View, fx: &mut Vec<Effect>) {
    match view {
        View::Unified => fx.extend(state.accounts.iter().map(|a| Effect::Sync(a.id.clone()))),
        View::Mailbox { account, .. } => fx.push(Effect::Sync(account.clone())),
    }
}

fn is_loading(state: &AppState, id: &MessageId) -> bool {
    state.selection.message.as_ref() == Some(id)
        && matches!(&state.reader, Reader::Loading(cur) if cur == id)
}

fn awaiting(state: &AppState, text: &str) -> bool {
    state.search.state == SearchState::Searching && state.search.text == text
}

fn is_hidden(state: &AppState, id: &MessageId) -> bool {
    Overlay::from_ops(&state.pending_ops).is_hidden(id)
}

// ---- selection ------------------------------------------------------------------------------

fn select_view(state: &mut AppState, view: &View, fx: &mut Vec<Effect>) {
    if !view_known(state, view) {
        return;
    }
    state.selection = Selection {
        view: view.clone(),
        message: None,
        multi: Vec::new(),
        anchor: None,
    };
    state.reader = Reader::None;
    state.search = Search::default();
    ensure_list(state, view, fx);
    sync_view(state, view, fx);
}

fn select_message(state: &mut AppState, id: Option<MessageId>, fx: &mut Vec<Effect>) {
    state.selection.multi.clear();
    let Some(id) = id else {
        state.selection.message = None;
        state.selection.anchor = None;
        state.reader = Reader::None;
        return;
    };
    if is_hidden(state, &id) {
        return;
    }
    state.selection.anchor = Some(id.clone());
    if state.selection.message.as_ref() == Some(&id)
        && matches!(state.reader, Reader::Loading(_) | Reader::Loaded { .. })
    {
        return;
    }
    state.selection.message = Some(id.clone());
    state.reader = Reader::Loading(id.clone());
    fx.push(Effect::FetchBody(id));
}

fn select_messages(
    state: &mut AppState,
    ids: Vec<MessageId>,
    anchor: Option<MessageId>,
    fx: &mut Vec<Effect>,
) {
    let overlay = Overlay::from_ops(&state.pending_ops);
    let mut seen = HashSet::new();
    let ids: Vec<MessageId> = ids
        .into_iter()
        .filter(|id| !overlay.is_hidden(id) && seen.insert(id.clone()))
        .collect();
    let anchor = anchor.filter(|a| !overlay.is_hidden(a));
    match ids.len() {
        0 => select_message(state, None, fx),
        1 => {
            select_message(state, ids.into_iter().next(), fx);
            state.selection.anchor = anchor.or_else(|| state.selection.message.clone());
        }
        _ => {
            state.selection.message = None;
            state.reader = Reader::None;
            state.selection.multi = ids;
            state.selection.anchor = anchor;
        }
    }
}

fn load_more(state: &mut AppState, fx: &mut Vec<Effect>) {
    let view = state.selection.view.clone();
    if let Some(list) = state.lists.get_mut(&view) {
        if !list.loading && !list.end_reached {
            list.loading = true;
            fx.push(Effect::LoadMore {
                view,
                before: list.items.last().map(|m| m.date),
            });
        }
    }
}

// ---- operations -----------------------------------------------------------------------------

fn user_op(
    state: &mut AppState,
    kind: &OpKind,
    targets: Vec<MessageId>,
    now: Timestamp,
    fx: &mut Vec<Effect>,
) {
    state.advance_clock(now);
    if matches!(kind, OpKind::Star(_)) && !state.settings.star {
        return;
    }
    let mut seen = HashSet::new();
    let mut groups: BTreeMap<AccountId, Vec<MessageId>> = BTreeMap::new();
    for id in targets {
        if seen.insert(id.clone()) {
            groups.entry(id.account.clone()).or_default().push(id);
        }
    }
    for ids in groups.into_values() {
        let id = state.alloc_op_id();
        let originals = optimistic::apply(state, kind, &ids);
        let op = PendingOp {
            id,
            kind: kind.clone(),
            targets: ids,
            not_before: now.plus_millis(UNDO_WINDOW_MS),
            attempts: 0,
        };
        state.push_toast(Some(id), kind.toast_text().to_owned(), op.not_before);
        state.pending_ops.push(TrackedOp {
            op: op.clone(),
            phase: OpPhase::Undoable,
            originals,
        });
        fx.push(Effect::EnqueueOp(op));
    }
}

fn undo(state: &mut AppState, id: OpId, fx: &mut Vec<Effect>) {
    let Some(pos) = state
        .pending_ops
        .iter()
        .position(|t| t.op.id == id && t.phase == OpPhase::Undoable)
    else {
        return;
    };
    let tracked = state.pending_ops.remove(pos);
    state.remove_op_toast(id);
    optimistic::restore(state, &tracked);
    fx.push(Effect::CancelOp(id));
}

fn dismiss_toast(state: &mut AppState, id: ToastId, fx: &mut Vec<Effect>) {
    let Some(pos) = state.toasts.iter().position(|t| t.id == id) else {
        return;
    };
    let toast = state.toasts.remove(pos);
    if let Some(op) = toast.op_id {
        release_op(state, op, fx);
    }
}

/// Move an undoable op to `Executing` and tell the runtime.
fn release_op(state: &mut AppState, id: OpId, fx: &mut Vec<Effect>) {
    if let Some(t) = state
        .pending_ops
        .iter_mut()
        .find(|t| t.op.id == id && t.phase == OpPhase::Undoable)
    {
        t.phase = OpPhase::Executing;
        fx.push(Effect::ExecuteOp(id));
    }
}

fn tick(state: &mut AppState, now: Timestamp, fx: &mut Vec<Effect>) {
    state.advance_clock(now);
    let due: Vec<OpId> = state
        .pending_ops
        .iter()
        .filter(|t| t.phase == OpPhase::Undoable && now >= t.op.not_before)
        .map(|t| t.op.id)
        .collect();
    for id in due {
        state.remove_op_toast(id);
        release_op(state, id, fx);
    }
    state.toasts.retain(|t| t.expires_at > now);
}

fn op_failed(state: &mut AppState, id: OpId, retryable: bool, error: &str, fx: &mut Vec<Effect>) {
    let Some(pos) = state.pending_ops.iter().position(|t| t.op.id == id) else {
        return;
    };
    if retryable {
        state.pending_ops[pos].op.attempts += 1;
        return;
    }
    let tracked = state.pending_ops.remove(pos);
    state.remove_op_toast(id);
    optimistic::restore(state, &tracked);
    let expires = state.now.plus_millis(TOAST_MS);
    state.push_toast(
        None,
        format!("{} failed: {error}", tracked.op.kind.toast_text()),
        expires,
    );
    fx.push(Effect::CancelOp(id));
}

fn restore_ops(state: &mut AppState, ops: Vec<PendingOp>, next_op_id: u64) {
    for op in ops {
        if state.pending_ops.iter().any(|t| t.op.id == op.id) {
            continue;
        }
        state.next_op_id = state.next_op_id.max(op.id.0 + 1);
        optimistic::apply(state, &op.kind, &op.targets);
        state.pending_ops.push(TrackedOp {
            op,
            phase: OpPhase::Executing,
            originals: Vec::new(),
        });
    }
    state.next_op_id = state.next_op_id.max(next_op_id);
}

// ---- sync -----------------------------------------------------------------------------------

fn accounts_loaded(state: &mut AppState, accounts: Vec<Account>, fx: &mut Vec<Effect>) {
    state.accounts = accounts;
    let known = |id: &AccountId| state.accounts.iter().any(|a| &a.id == id);
    let lists_ok: Vec<View> = state
        .lists
        .keys()
        .filter(|v| matches!(v, View::Mailbox { account, .. } if !known(account)))
        .cloned()
        .collect();
    for v in lists_ok {
        state.lists.remove(&v);
    }
    let accounts = state.accounts.clone();
    state
        .connectivity
        .retain(|id, _| accounts.iter().any(|a| &a.id == id));
    state
        .indexing
        .retain(|id, _| accounts.iter().any(|a| &a.id == id));
    if !view_known(state, &state.selection.view) {
        state.selection = Selection::default();
        state.reader = Reader::None;
    }
    let view = state.selection.view.clone();
    ensure_list(state, &view, fx);
    fx.extend(accounts.iter().map(|a| Effect::Sync(a.id.clone())));
}

#[allow(clippy::too_many_arguments)] // mirrors the fields of Action::HeadersSynced
fn headers_synced(
    state: &mut AppState,
    account: &AccountId,
    mailbox: &str,
    messages: Vec<MessageSummary>,
    removed: &[MessageId],
    new_mail: bool,
    fx: &mut Vec<Effect>,
) {
    let Some(inbox) = state
        .accounts
        .iter()
        .find(|a| &a.id == account)
        .map(|a| is_inbox(a, mailbox))
    else {
        return;
    };
    let overlay = Overlay::from_ops(&state.pending_ops);
    let mut incoming = Vec::with_capacity(messages.len());
    for mut m in messages {
        if &m.id.account == account && m.id.mailbox == mailbox && overlay.apply(&mut m) {
            incoming.push(m);
        }
    }
    let own = View::mailbox(account.clone(), mailbox);
    if new_mail && inbox && state.settings.notifications {
        let known: HashSet<&MessageId> = state
            .lists
            .get(&own)
            .into_iter()
            .flat_map(|l| l.items.iter().map(|m| &m.id))
            .collect();
        let fresh: Vec<&MessageSummary> = incoming
            .iter()
            .filter(|m| !m.flags.contains(Flags::SEEN) && !known.contains(&m.id))
            .collect();
        if !fresh.is_empty() {
            fx.push(Effect::NewMail(fresh.into_iter().cloned().collect()));
        }
    }
    let gone: HashSet<&MessageId> = removed.iter().collect();
    let mut views = vec![own.clone()];
    if inbox {
        views.push(View::Unified);
    }
    for view in views {
        let list = state.lists.entry(view).or_default();
        list.items.retain(|m| !gone.contains(&m.id));
        let mut rows = incoming.clone();
        list.window(&mut rows);
        list.merge(rows);
    }
    if state
        .selection
        .message
        .as_ref()
        .is_some_and(|m| gone.contains(m))
    {
        state.selection.message = None;
        state.reader = Reader::None;
    }
    state.selection.multi.retain(|m| !gone.contains(m));
    if state
        .selection
        .anchor
        .as_ref()
        .is_some_and(|a| gone.contains(a))
    {
        state.selection.anchor = None;
    }
    state.search.results.retain(|m| !gone.contains(m));
    state.search.summaries.retain(|m| !gone.contains(&m.id));
}

/// The unified list has reached its end when every account's inbox has.
/// A page from the local cache arrived: merge it (hiding rows of pending operations).
fn page_loaded(
    state: &mut AppState,
    view: &View,
    messages: Vec<MessageSummary>,
    end_reached: bool,
) {
    let overlay = Overlay::from_ops(&state.pending_ops);
    let rows: Vec<MessageSummary> = messages
        .into_iter()
        .filter_map(|mut m| overlay.apply(&mut m).then_some(m))
        .collect();
    let list = state.lists.entry(view.clone()).or_default();
    list.paged = true;
    list.loading = false;
    list.merge(rows);
    if end_reached {
        list.end_reached = true;
    }
}

fn sync_failed(state: &mut AppState, account: &AccountId, error: &str) {
    for (view, list) in &mut state.lists {
        let affected = match view {
            View::Unified => true,
            View::Mailbox { account: a, .. } => a == account,
        };
        if affected {
            list.loading = false;
        }
    }
    let expires = state.now.plus_millis(TOAST_MS);
    state.push_toast(None, format!("Sync failed: {error}"), expires);
}

fn connectivity(
    state: &mut AppState,
    account: AccountId,
    conn: Connectivity,
    fx: &mut Vec<Effect>,
) {
    if !state.accounts.iter().any(|a| a.id == account) {
        return;
    }
    let before = state
        .connectivity
        .insert(account.clone(), conn)
        .unwrap_or_default();
    if before == Connectivity::Offline && conn == Connectivity::Online {
        fx.push(Effect::Sync(account));
    }
}

// ---- search ---------------------------------------------------------------------------------

fn search(state: &mut AppState, text: &str, fx: &mut Vec<Effect>) {
    let text = text.trim();
    if text.is_empty() {
        state.search = Search::default();
        return;
    }
    if state.search.text == text
        && matches!(
            state.search.state,
            SearchState::Searching | SearchState::Done
        )
    {
        return;
    }
    let query = parse_query(text);
    text.clone_into(&mut state.search.text);
    state.search.query = query.clone();
    state.search.state = SearchState::Searching;
    fx.push(Effect::RunSearch {
        query,
        text: text.to_owned(),
    });
}

fn search_results(state: &mut AppState, text: &str, ids: Vec<MessageId>) {
    if !awaiting(state, text) {
        return;
    }
    let overlay = Overlay::from_ops(&state.pending_ops);
    let mut seen = HashSet::new();
    state.search.results = ids
        .into_iter()
        .filter(|id| !overlay.is_hidden(id) && seen.insert(id.clone()))
        .collect();
    state.search.state = SearchState::Done;
    let keep: HashSet<&MessageId> = state.search.results.iter().collect();
    state.search.summaries.retain(|m| keep.contains(&m.id));
}

// ---- sending and settings -------------------------------------------------------------------

fn send(state: &mut AppState, draft: Draft, fx: &mut Vec<Effect>) {
    if draft.to.is_empty() && draft.cc.is_empty() && draft.bcc.is_empty() {
        let expires = state.now.plus_millis(TOAST_MS);
        state.push_toast(None, "Add at least one recipient".into(), expires);
        return;
    }
    let id = SendId(state.next_send_id);
    state.next_send_id += 1;
    let draft = Arc::new(draft);
    state.outbox.push(OutboxEntry {
        id,
        draft: Arc::clone(&draft),
        status: SendStatus::Sending,
    });
    fx.push(Effect::Send {
        id,
        draft: Box::new((*draft).clone()),
    });
}

fn retry_send(state: &mut AppState, id: SendId, fx: &mut Vec<Effect>) {
    if let Some(e) = state
        .outbox
        .iter_mut()
        .find(|e| e.id == id && matches!(e.status, SendStatus::Failed(_)))
    {
        e.status = SendStatus::Sending;
        fx.push(Effect::Send {
            id,
            draft: Box::new((*e.draft).clone()),
        });
    }
}

fn set_features(state: &mut AppState, flags: FeatureFlags, fx: &mut Vec<Effect>) {
    if state.settings != flags {
        state.settings = flags;
        fx.push(Effect::PersistSettings(flags));
    }
}

// ---- small event handlers -------------------------------------------------------------------

fn body_loaded(state: &mut AppState, id: MessageId, result: Result<ParsedMessage, String>) {
    if is_loading(state, &id) {
        state.reader = match result {
            Ok(parsed) => Reader::Loaded {
                id,
                parsed: Arc::new(parsed),
            },
            Err(error) => Reader::Failed { id, error },
        };
    }
}

fn search_failed(state: &mut AppState, text: &str, error: String) {
    if awaiting(state, text) {
        state.search.results.clear();
        state.search.state = SearchState::Failed(error);
    }
}

fn index_progress(state: &mut AppState, account: AccountId, done: u64, total: u64) {
    if !state.accounts.iter().any(|a| a.id == account) {
        return;
    }
    if total == 0 || done >= total {
        state.indexing.remove(&account);
    } else {
        state
            .indexing
            .insert(account, IndexProgress { done, total });
    }
}

fn send_finished(state: &mut AppState, id: SendId) {
    state.outbox.retain(|e| e.id != id);
    let expires = state.now.plus_millis(TOAST_MS);
    state.push_toast(None, "Message sent".into(), expires);
}

fn send_failed(state: &mut AppState, id: SendId, error: String, fx: &mut Vec<Effect>) {
    if let Some(e) = state.outbox.iter_mut().find(|e| e.id == id) {
        fx.push(Effect::ShowError(format!(
            "Could not send \"{}\": {error}",
            e.draft.subject
        )));
        e.status = SendStatus::Failed(error);
    }
}
