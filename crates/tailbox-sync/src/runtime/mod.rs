//! [`SyncRuntime`] and [`SyncHandle`]: the entry point for the app's effect runner.
//!
//! The GTK app drives sync exclusively through a [`SyncHandle`]: it hands every reducer
//! [`Effect`] to [`SyncHandle::apply`] and feeds every [`Action`] arriving on the event
//! receiver back into the reducer. All handle methods are synchronous and non-blocking, so
//! they are safe on the GTK main thread; the receiver is an [`async_channel::Receiver`],
//! which `glib::MainContext::spawn_local` can await.
//!
//! ```no_run
//! use std::sync::Arc;
//! use tailbox_core::{Action, Effect};
//! use tailbox_sync::runtime::{AccountWiring, RuntimeDeps, SyncRuntime};
//!
//! // On the tokio runtime thread (or inside `Runtime::block_on` / `enter`):
//! async fn app(deps: RuntimeDeps, wiring: AccountWiring) {
//!     let account = wiring.account.id.clone();
//!     let (runtime, events) = SyncRuntime::start(deps);
//!     let sync = runtime.handle(); // Clone + Send: move it to the GTK thread
//!     sync.add_account(wiring);
//!
//!     // The effect runner: effects the runtime does not handle come back as `Err`.
//!     for effect in [Effect::Sync(account), Effect::Notify("New mail".into())] {
//!         if let Err(ui_effect) = sync.apply(effect) {
//!             // Notify / PersistSettings / ShowError: handle on the UI side.
//!             let _ = ui_effect;
//!         }
//!     }
//!
//!     // The UI loop: every event is an `Action` for the reducer.
//!     while let Ok(action) = events.recv().await {
//!         if let Action::HeadersSynced { .. } = action {
//!             // reduce(&mut state, action) ...
//!             break;
//!         }
//!     }
//!     runtime.shutdown().await;
//! }
//! ```
//!
//! # Routing
//!
//! A dispatcher task receives the handle's messages over an unbounded channel:
//!
//! | Effect | Goes to | Unknown account |
//! |---|---|---|
//! | `Sync(account)` | that actor, coalesced while one is queued | `SyncFailed` |
//! | `FetchBody(id)` | the actor of `id.account`, after [`BODY_FETCH_DEBOUNCE`] without a newer `FetchBody` (only the newest is sent) | `BodyFailed` |
//! | `EnqueueOp(op)` | the actor of `op.targets[0].account` (owner remembered) | `OpFailed { retryable: false }` |
//! | `ExecuteOp(id)` / `CancelOp(id)` | the actor owning the op | `OpFailed { retryable: false }` / repository cleanup |
//! | `Send { id, draft }` | the actor whose address equals `draft.from` (ignoring case), else the first account | `SendFailed` |
//! | `RunSearch` | the search index (blocking pool, at most [`SEARCH_LIMIT`] hits) | — |
//! | `LoadMore` | the repository (next page of [`PAGE`] rows, answered with `PageLoaded`) | — |
//! | `Notify`, `NewMail`, `PersistSettings`, `ShowError` | returned as `Err` by [`SyncHandle::apply`] | — |
//!
//! At start the dispatcher reads the persisted op queue, emits [`Action::RestoreOps`] once
//! (before any other event), and hands each op to its account's actor as soon as that account
//! is added; ops of accounts not added yet are kept until then. Each actor restores its own
//! outbox when it starts.
//!
//! # `LoadMore`
//!
//! The next page is computed from the repository, not from per-view offsets (the reducer's
//! lists also grow through sync events, so a tracked offset would drift). Rows newer than
//! `before` are skipped; rows dated exactly `before` are included again (the reducer merges
//! duplicates by id, and this never loses rows that share the last row's date), until
//! [`PAGE`] rows strictly older than `before` are collected. The answer is one
//! `PageLoaded` event for the view that asked; `end_reached` is true when the repository has
//! nothing more. The reducer requests the first page (`before: None`) when a list is first
//! shown, so a restarted app shows the cached mail. Messages back-filled from the server
//! arrive through the actor's own `HeadersSynced` events; the reducer adds those only inside
//! the loaded window, and older ones come with the next page (they are stored first).

mod load_more;
#[cfg(test)]
mod tests;

use crate::actor::{AccountActor, ActorCommand, ActorHandle};
use crate::connect::ImapConnector;
use crate::context::{AccountContext, EventSink, PauseSwitch, blocking};
use crate::outbox::OutboxStore;
use crate::settings::SyncSettings;
use crate::time::Deadline;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tailbox_core::{
    Account, AccountId, Action, BodyCache, Clock, Effect, MailRepository, MessageId, OpId,
    PendingOp, SearchIndex, SmtpPort,
};
use tokio::task::{JoinHandle, JoinSet};

pub use load_more::PAGE;

/// Most hits a `RunSearch` returns.
pub const SEARCH_LIMIT: u32 = 200;
/// Most hits whose display data a search fetches.
const SEARCH_SUMMARY_LIMIT: usize = 200;

/// How long a `FetchBody` waits for a newer one before it is sent to the actor.
///
/// Holding an arrow key selects a message every 30 ms or so; fetching and parsing each one
/// would load every message passed through. Only the message the selection settles on is
/// fetched. Longer than a typical key-repeat interval, short enough to feel instant.
pub const BODY_FETCH_DEBOUNCE: Duration = Duration::from_millis(120);

/// How long [`SyncRuntime::shutdown`] (and account removal) waits for an actor to stop
/// before aborting its task.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Storage, clock and settings shared by every account.
pub struct RuntimeDeps {
    /// Header cache, sync state and op queue.
    pub repo: Arc<dyn MailRepository>,
    /// Full-text index.
    pub index: Arc<dyn SearchIndex>,
    /// Raw message cache.
    pub cache: Arc<dyn BodyCache>,
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// Outbox persistence.
    pub outbox: Arc<dyn OutboxStore>,
    /// Sync tunables (the same for every account).
    pub settings: SyncSettings,
}

impl fmt::Debug for RuntimeDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeDeps")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// One account and its protocol adapters.
pub struct AccountWiring {
    /// The account.
    pub account: Account,
    /// Opens IMAP sessions (command and IDLE).
    pub imap: Arc<dyn ImapConnector>,
    /// Sends mail.
    pub smtp: Arc<dyn SmtpPort>,
}

impl fmt::Debug for AccountWiring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountWiring")
            .field("account", &self.account.id)
            .field("imap", &self.imap)
            .finish_non_exhaustive()
    }
}

/// A message from a [`SyncHandle`] to the dispatcher.
enum Msg {
    Add(AccountWiring),
    Remove(AccountId),
    Effect(Effect),
    Shutdown,
}

/// The running sync runtime: the dispatcher task and, through it, one actor per account.
#[derive(Debug)]
pub struct SyncRuntime {
    handle: SyncHandle,
    task: JoinHandle<()>,
}

impl SyncRuntime {
    /// Start the dispatcher. Must be called inside a tokio runtime (it spawns tasks).
    ///
    /// Returns the runtime and the event receiver the GTK main loop reads; every event is a
    /// core [`Action`] for the reducer. The first event is always [`Action::RestoreOps`].
    pub fn start(deps: RuntimeDeps) -> (Self, async_channel::Receiver<Action>) {
        let (events, rx) = EventSink::channel();
        let (tx, msgs) = async_channel::unbounded();
        let pause = PauseSwitch::new();
        let dispatcher = Dispatcher {
            deps,
            events,
            pause: pause.clone(),
            actors: Vec::new(),
            orphans: Vec::new(),
            owners: HashMap::new(),
            retired: Vec::new(),
            helpers: JoinSet::new(),
            pending_body: None,
        };
        let task = tokio::spawn(dispatcher.run(msgs));
        (
            Self {
                handle: SyncHandle { tx, pause },
                task,
            },
            rx,
        )
    }

    /// A handle for the app (cheap to clone).
    pub fn handle(&self) -> SyncHandle {
        self.handle.clone()
    }

    /// Stop every actor and await all tasks (actors are aborted after [`SHUTDOWN_GRACE`]).
    /// Afterwards the handles silently drop whatever they are given.
    pub async fn shutdown(self) {
        let _ = self.handle.tx.try_send(Msg::Shutdown);
        let _ = self.task.await;
    }
}

/// The app's handle to the runtime. `Send + Sync + Clone`; every method is synchronous and
/// non-blocking, so it is safe to call on the GTK main thread.
#[derive(Clone)]
pub struct SyncHandle {
    tx: async_channel::Sender<Msg>,
    pause: PauseSwitch,
}

impl fmt::Debug for SyncHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncHandle")
            .field("closed", &self.tx.is_closed())
            .finish_non_exhaustive()
    }
}

impl SyncHandle {
    fn post(&self, msg: Msg) {
        if self.tx.try_send(msg).is_err() {
            tracing::debug!("sync runtime stopped; request dropped");
        }
    }

    /// Start an actor for the account (replacing one with the same id). It restores its
    /// outbox and the persisted ops of the account, connects and syncs.
    pub fn add_account(&self, wiring: AccountWiring) {
        self.post(Msg::Add(wiring));
    }

    /// Stop the account's actor. Later effects for it get the unknown-account answers.
    pub fn remove_account(&self, id: &AccountId) {
        self.post(Msg::Remove(id.clone()));
    }

    /// Route one reducer effect (see the [module docs](self)).
    ///
    /// Returns `Err(effect)` for effects that are not the runtime's job (`Notify`, `NewMail`,
    /// `PersistSettings`, `ShowError`) so the app handles them on the UI side.
    #[allow(
        clippy::result_large_err,
        reason = "the effect is handed back unchanged; boxing would only add an allocation per UI effect"
    )]
    pub fn apply(&self, effect: Effect) -> Result<(), Effect> {
        match effect {
            Effect::Notify(_)
            | Effect::NewMail(_)
            | Effect::PersistSettings(_)
            | Effect::ShowError(_) => Err(effect),
            effect => {
                self.post(Msg::Effect(effect));
                Ok(())
            }
        }
    }

    /// Pause (`true`, metered network) or resume the initial index of every account.
    pub fn set_metered(&self, metered: bool) {
        self.pause.set_paused(metered);
    }
}

/// One running actor.
struct Entry {
    account: Account,
    handle: ActorHandle,
    task: JoinHandle<()>,
}

/// State of the dispatcher task.
struct Dispatcher {
    deps: RuntimeDeps,
    events: EventSink,
    pause: PauseSwitch,
    /// Running actors, in the order the accounts were added.
    actors: Vec<Entry>,
    /// Restored ops whose account has not been added yet.
    orphans: Vec<PendingOp>,
    /// Which account an op belongs to.
    owners: HashMap<OpId, AccountId>,
    /// Tasks of removed actors (awaited at shutdown).
    retired: Vec<JoinHandle<()>>,
    /// Search and load-more tasks.
    helpers: JoinSet<()>,
    /// The newest `FetchBody` still waiting out [`BODY_FETCH_DEBOUNCE`].
    pending_body: Option<(Deadline, MessageId)>,
}

fn unknown(account: &AccountId) -> String {
    format!("unknown account {account}")
}

fn owner_of(op: &PendingOp) -> Option<&AccountId> {
    op.targets.first().map(|t| &t.account)
}

impl Dispatcher {
    async fn run(mut self, msgs: async_channel::Receiver<Msg>) {
        self.restore_ops().await;
        loop {
            let msg = match self.pending_body {
                None => msgs.recv().await.ok(),
                Some((deadline, _)) => match deadline.timeout(msgs.recv()).await {
                    Some(received) => received.ok(),
                    None => {
                        self.flush_body();
                        continue;
                    }
                },
            };
            let Some(msg) = msg else { break };
            match msg {
                Msg::Add(wiring) => self.add(wiring),
                Msg::Remove(id) => self.remove(&id),
                Msg::Effect(effect) => self.route(effect),
                Msg::Shutdown => break,
            }
        }
        self.stop_all().await;
    }

    fn emit(&self, action: Action) {
        self.events.emit(action);
    }

    fn actor(&self, account: &AccountId) -> Option<&ActorHandle> {
        self.actors
            .iter()
            .find(|e| &e.account.id == account)
            .map(|e| &e.handle)
    }

    async fn restore_ops(&mut self) {
        let repo = Arc::clone(&self.deps.repo);
        let loaded = blocking(move || Ok((repo.pending_ops(), repo.next_op_id()))).await;
        let (ops, next) = loaded.unwrap_or_else(|e| (Err(e.clone()), Err(e)));
        let ops = ops.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "could not load the op queue");
            Vec::new()
        });
        let fallback = ops.iter().map(|o| o.id.0 + 1).max().unwrap_or(1);
        let next_op_id = next.map_or_else(
            |e| {
                tracing::warn!(error = %e, "could not read the next op id");
                fallback
            },
            |id| id.0.max(fallback),
        );
        let mut unusable = Vec::new();
        for op in &ops {
            match owner_of(op) {
                Some(account) => {
                    self.owners.insert(op.id, account.clone());
                    self.orphans.push(op.clone());
                }
                None => unusable.push(op.id),
            }
        }
        self.emit(Action::RestoreOps { ops, next_op_id });
        // An op without targets can never run: let the reducer give up on it (it answers
        // with `CancelOp`, which removes it from the repository).
        for op in unusable {
            self.emit(Action::OpFailed {
                op,
                retryable: false,
                error: "operation has no targets".into(),
            });
        }
    }

    fn add(&mut self, wiring: AccountWiring) {
        let id = wiring.account.id.clone();
        self.remove(&id);
        let ctx = AccountContext {
            account: wiring.account.clone(),
            repo: Arc::clone(&self.deps.repo),
            index: Arc::clone(&self.deps.index),
            cache: Arc::clone(&self.deps.cache),
            clock: Arc::clone(&self.deps.clock),
            events: self.events.clone(),
            settings: self.deps.settings.clone(),
            pause: self.pause.gate(),
        };
        let actor = AccountActor::new(ctx, wiring.imap, wiring.smtp, Arc::clone(&self.deps.outbox));
        let handle = actor.handle();
        let task = actor.spawn();
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.orphans)
            .into_iter()
            .partition(|op| owner_of(op) == Some(&id));
        self.orphans = rest;
        if !mine.is_empty() {
            handle.send(ActorCommand::Restore(mine));
        }
        self.actors.push(Entry {
            account: wiring.account,
            handle,
            task,
        });
    }

    fn remove(&mut self, id: &AccountId) {
        self.retired.retain(|t| !t.is_finished());
        if let Some(pos) = self.actors.iter().position(|e| &e.account.id == id) {
            let entry = self.actors.remove(pos);
            entry.handle.send(ActorCommand::Shutdown);
            self.retired.push(entry.task);
        }
    }

    fn route(&mut self, effect: Effect) {
        match effect {
            Effect::Sync(account) => match self.actor(&account) {
                Some(h) => {
                    h.send(ActorCommand::Sync { new_mail: false });
                }
                None => self.emit(Action::SyncFailed {
                    error: unknown(&account),
                    account,
                }),
            },
            Effect::FetchBody(id) => {
                // Superseded requests are dropped: the reducer ignores their answers anyway.
                self.pending_body = Some((Deadline::after(BODY_FETCH_DEBOUNCE), id));
            }
            Effect::EnqueueOp(op) => self.enqueue(op),
            Effect::ExecuteOp(id) => self.execute(id),
            Effect::CancelOp(id) => self.cancel(id),
            Effect::Send { id, draft } => {
                let target = self
                    .actors
                    .iter()
                    .find(|e| e.account.email.eq_ignore_ascii_case(&draft.from.email))
                    .or_else(|| self.actors.first());
                match target {
                    Some(e) => {
                        e.handle.send(ActorCommand::Send { id, draft });
                    }
                    None => self.emit(Action::SendFailed {
                        id,
                        error: "no account to send from".into(),
                    }),
                }
            }
            Effect::SaveDraft { account, draft } => {
                if let Some(h) = self.actor(&account) {
                    h.send(ActorCommand::SaveDraft(draft));
                } else {
                    tracing::warn!(%account, "draft for an unknown account dropped");
                }
            }
            Effect::RunSearch { query, text } => {
                let index = Arc::clone(&self.deps.index);
                let repo = Arc::clone(&self.deps.repo);
                let events = self.events.clone();
                self.spawn_helper(async move {
                    let result = blocking(move || index.search(&query, SEARCH_LIMIT)).await;
                    match result {
                        Ok(ids) => {
                            events.emit(Action::SearchResults {
                                text: text.clone(),
                                ids: ids.clone(),
                            });
                            // Display data for the hits; a failure leaves the rows to the ids.
                            let shown: Vec<_> =
                                ids.into_iter().take(SEARCH_SUMMARY_LIMIT).collect();
                            if let Ok(messages) = blocking(move || repo.get_messages(&shown)).await
                            {
                                events.emit(Action::SearchSummaries { text, messages });
                            }
                        }
                        Err(e) => events.emit(Action::SearchFailed {
                            text,
                            error: e.to_string(),
                        }),
                    }
                });
            }
            Effect::LoadMore { view, before } => {
                let repo = Arc::clone(&self.deps.repo);
                let events = self.events.clone();
                let accounts = self.actors.iter().map(|e| e.account.clone()).collect();
                self.spawn_helper(load_more::run(repo, events, view, before, accounts));
            }
            other @ (Effect::Notify(_)
            | Effect::NewMail(_)
            | Effect::PersistSettings(_)
            | Effect::ShowError(_)) => {
                tracing::warn!(effect = ?other, "UI effect reached the sync runtime; ignored");
            }
        }
    }

    /// Send the pending `FetchBody`, whose quiet period is over, to its actor.
    fn flush_body(&mut self) {
        let Some((_, id)) = self.pending_body.take() else {
            return;
        };
        if let Some(h) = self.actor(&id.account) {
            h.send(ActorCommand::FetchBody(id));
        } else {
            let error = unknown(&id.account);
            self.emit(Action::BodyFailed(id, error));
        }
    }

    fn spawn_helper(&mut self, task: impl Future<Output = ()> + Send + 'static) {
        while self.helpers.try_join_next().is_some() {}
        self.helpers.spawn(task);
    }

    fn enqueue(&mut self, op: PendingOp) {
        let id = op.id;
        let target = owner_of(&op)
            .cloned()
            .and_then(|a| self.actor(&a).cloned().map(|h| (a, h)));
        if let Some((account, handle)) = target {
            self.owners.insert(id, account);
            handle.send(ActorCommand::Enqueue(op));
        } else {
            let error = owner_of(&op).map_or_else(|| "operation has no targets".into(), unknown);
            self.emit(Action::OpFailed {
                op: id,
                retryable: false,
                error,
            });
        }
    }

    fn execute(&self, id: OpId) {
        let account = self.owners.get(&id);
        match account.and_then(|a| self.actor(a)) {
            Some(h) => {
                h.send(ActorCommand::Release(id));
            }
            // A restored op waits for its account; it runs when the account is added.
            None if self.orphans.iter().any(|o| o.id == id) => {}
            None => self.emit(Action::OpFailed {
                op: id,
                retryable: false,
                error: account.map_or_else(|| format!("unknown operation {}", id.0), unknown),
            }),
        }
    }

    fn cancel(&mut self, id: OpId) {
        let account = self.owners.remove(&id);
        if let Some(h) = account.as_ref().and_then(|a| self.actor(a)) {
            h.send(ActorCommand::Cancel(id));
            return;
        }
        // No actor: forget the op here and in the repository.
        self.orphans.retain(|o| o.id != id);
        let repo = Arc::clone(&self.deps.repo);
        self.spawn_helper(async move {
            if let Err(e) = blocking(move || repo.remove_op(id)).await {
                tracing::warn!(op = id.0, error = %e, "could not remove op");
            }
        });
    }

    async fn stop_all(&mut self) {
        let mut tasks = std::mem::take(&mut self.retired);
        for entry in self.actors.drain(..) {
            entry.handle.send(ActorCommand::Shutdown);
            tasks.push(entry.task);
        }
        for mut task in tasks {
            if crate::time::timeout(SHUTDOWN_GRACE, &mut task)
                .await
                .is_none()
            {
                task.abort();
                let _ = task.await;
            }
        }
        while self.helpers.join_next().await.is_some() {}
    }
}
