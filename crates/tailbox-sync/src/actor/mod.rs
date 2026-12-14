//! One [`AccountActor`] per account: the command connection with reconnect and backoff, the
//! op queue, the outbox, background back-fill and indexing, and IDLE (DESIGN.md §2.5).
//!
//! The actor is a single tokio task running one `select!` loop. It owns everything that
//! talks to the account's servers, so calls into the [`SyncEngine`], the [`OpExecutor`] and
//! the [`Outbox`] are serialized by construction. The outside world talks to it only through
//! [`ActorCommand`]s sent with an [`ActorHandle`] (non-blocking, safe from any thread), and
//! hears back through the core [`Action`]s the components emit on the context's
//! [`EventSink`](crate::context::EventSink).
//!
//! # Connection state machine
//!
//! ```text
//!                 spawn
//!                   │
//!                   ▼
//!   ┌──────────► Connecting ── connect + CAPABILITY ok ──► Online ──┐
//!   │               │           emit Online (on change),            │
//!   │               │           backoff.reset(), sync_all(false),   │ reconnect-worthy error
//!   │               │           start IDLE / poll timer             │ (Offline, Transient, Auth)
//!   │               │                                               │ from any IMAP call
//!   │               └── error ──► Backoff(delay) ◄──────────────────┘
//!   │                             emit Offline (on change),
//!   │                             delay = jittered base·2ⁿ ≤ max
//!   └────────── delay elapsed ──────────┘
//!
//!   Shutdown command (or every handle dropped) ─► stop IDLE, end the task
//! ```
//!
//! Reconnect delays come from a [`Backoff`] over `settings.reconnect_base ..
//! settings.reconnect_max`, seeded from the account id (deterministic jitter in tests) and
//! reset after every successful connect. `ConnectivityChanged` is emitted only when the
//! state actually changes (the first determination is always emitted). A non-retryable
//! connect error (for example a rejected password) is additionally reported once as
//! `SyncFailed`, so the user learns why the account stays offline.
//!
//! # Work priority inside the loop (`biased`)
//!
//! 1. **Commands** ([`ActorCommand`]), so a body fetch, an undo or a send never waits behind
//!    background work.
//! 2. **Timers**: due ops and outbox items (`min` of their `next_wakeup`s), the poll timer,
//!    the end of a backoff delay.
//! 3. **Back-fill**: one [`SyncEngine::backfill_step`] per loop turn while there is work.
//! 4. **Index**: one [`SyncEngine::index_step`] per loop turn; `Paused` (metered network)
//!    waits for [`PauseGate::wait_until_resumed`], `Done` stops indexing until the next sync.
//!
//! # Commands
//!
//! * `Sync` / `SyncMailbox`: `sync_all` / `sync_mailbox`. Requests are **coalesced** per key
//!   (all folders, or one path): while one is queued, further ones only OR their `new_mail`
//!   flag into it. The sync done on (re)connect also serves (and swallows) full-sync
//!   requests queued before or during it, so the `Sync` the reducer answers to
//!   `ConnectivityChanged(Online)` does not trigger a second full sync. While offline a sync
//!   request is dropped: the actor always syncs when it reconnects. A non-retryable sync
//!   error is reported as `SyncFailed` and the session stays.
//! * `FetchBody`: `engine.fetch_body` → `BodyFetched` / `BodyFailed`. Offline, the body
//!   cache is tried (and parsed) before answering `BodyFailed`.
//! * `Enqueue` / `Release` / `Cancel` / `Restore`: straight to the [`OpExecutor`], online or
//!   not. Enqueue persists and holds the op; Cancel removes it: an op undone within its
//!   window never sends an IMAP command.
//! * `Send`: [`Outbox::submit`]; it is sent by the next timer turn when online.
//!
//! # Offline sending policy
//!
//! The outbox runs only while the IMAP command session is up. A message submitted offline
//! waits and is sent right after the reconnect. Sending over SMTP while IMAP is down would
//! lose the copy to Sent (a failed `APPEND` is retried, but only while a session is up), and IMAP being down
//! almost always means the network is down for SMTP too.
//!
//! # Push and poll
//!
//! With `settings.idle` on and a server advertising IDLE, a second task keeps an IDLE
//! connection on the Inbox (see the `idle` module docs): a change sends
//! `SyncMailbox { path: inbox, new_mail: true }`. Without IDLE the actor polls: a full
//! `sync_all(true)` [`POLL_INTERVAL`] after the last full sync.

mod idle;
#[cfg(test)]
pub(crate) mod tests;
mod watch;

use crate::backoff::Backoff;
use crate::connect::ImapConnector;
use crate::context::{AccountContext, PauseGate, blocking};
use crate::engine::{IndexStep, SyncEngine};
use crate::ops::OpExecutor;
use crate::outbox::OutboxStore;
use crate::send::Outbox;
use crate::time::sleep_until;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tailbox_core::state::{Connectivity, SendId};
use tailbox_core::{
    AccountId, Action, Capabilities, Draft, ImapPort, MailboxRole, MessageId, OpId, ParsedMessage,
    PendingOp, PortError, PortResult, SmtpPort, Timestamp,
};
use tokio::task::JoinHandle;
use watch::Watched;

/// How often an account without IDLE (setting off, or server without the extension) is
/// polled with a full `sync_all(true)`: 5 minutes after the last full sync.
pub const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// A request to an [`AccountActor`]. Send it with [`ActorHandle::send`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActorCommand {
    /// Sync every folder (`sync_all`). Coalesced while one is queued.
    Sync {
        /// The sync may find fresh arrivals worth a notification.
        new_mail: bool,
    },
    /// Sync one folder (`sync_mailbox`), e.g. the Inbox after IDLE reported a change.
    /// Coalesced per path while one is queued.
    SyncMailbox {
        /// Folder path.
        path: String,
        /// The sync may find fresh arrivals worth a notification.
        new_mail: bool,
    },
    /// Fetch and parse a body; answered with `BodyFetched` or `BodyFailed`.
    FetchBody(MessageId),
    /// `Effect::EnqueueOp`: persist and hold the op until released.
    Enqueue(PendingOp),
    /// `Effect::ExecuteOp`: the undo window is over.
    Release(OpId),
    /// `Effect::CancelOp`: drop the op (undo, or the reducer gave up on it).
    Cancel(OpId),
    /// Ops persisted by a previous run; due at once.
    Restore(Vec<PendingOp>),
    /// `Effect::Send`: queue in the outbox.
    Send {
        /// Correlation id.
        id: SendId,
        /// The message.
        draft: Box<Draft>,
    },
    /// `Effect::SaveDraft`: `APPEND` the unfinished message to the Drafts folder.
    SaveDraft(Box<Draft>),
    /// Stop the actor (and its IDLE task).
    Shutdown,
}

/// Coalescing key of a sync request: `None` = all folders, `Some(path)` = one folder.
type SyncKey = Option<String>;

/// Queued sync requests: key → OR of their `new_mail` flags. Shared by the handles (which
/// insert) and the actor (which takes).
type Tickets = Arc<Mutex<HashMap<SyncKey, bool>>>;

fn lock(t: &Tickets) -> MutexGuard<'_, HashMap<SyncKey, bool>> {
    t.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sync_key(cmd: &ActorCommand) -> Option<(SyncKey, bool)> {
    match cmd {
        ActorCommand::Sync { new_mail } => Some((None, *new_mail)),
        ActorCommand::SyncMailbox { path, new_mail } => Some((Some(path.clone()), *new_mail)),
        _ => None,
    }
}

/// Sending side of an actor. Cheap to clone, `Send + Sync`; every method is non-blocking.
#[derive(Debug, Clone)]
pub struct ActorHandle {
    account: AccountId,
    tx: async_channel::Sender<ActorCommand>,
    tickets: Tickets,
}

impl ActorHandle {
    /// The account the actor serves.
    pub fn account(&self) -> &AccountId {
        &self.account
    }

    /// Queue a command. Sync requests are coalesced: while a sync with the same key is
    /// queued, only its `new_mail` flag is updated. Returns `false` when the actor has
    /// stopped (the command is dropped).
    pub fn send(&self, cmd: ActorCommand) -> bool {
        let Some((key, new_mail)) = sync_key(&cmd) else {
            return self.tx.try_send(cmd).is_ok();
        };
        let mut tickets = lock(&self.tickets);
        if let Some(queued) = tickets.get_mut(&key) {
            *queued |= new_mail;
            return !self.tx.is_closed();
        }
        if self.tx.try_send(cmd).is_err() {
            return false;
        }
        tickets.insert(key, new_mail);
        true
    }

    /// True once the actor has stopped.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// A handle that does not keep the actor alive (held by the IDLE task).
#[derive(Debug, Clone)]
struct WeakActorHandle {
    account: AccountId,
    tx: async_channel::WeakSender<ActorCommand>,
    tickets: Tickets,
}

impl WeakActorHandle {
    fn upgrade(&self) -> Option<ActorHandle> {
        Some(ActorHandle {
            account: self.account.clone(),
            tx: self.tx.upgrade()?,
            tickets: Arc::clone(&self.tickets),
        })
    }
}

/// Connection state (see the [module docs](self)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Conn {
    Connecting,
    Online,
    Backoff {
        until: Timestamp,
    },
    /// The server rejected the credentials. Retrying would only hammer the login (and can lock
    /// the account), so nothing happens until the user asks for a sync again.
    NeedsCredentials,
}

/// The live command session.
#[derive(Debug, Clone)]
struct Session {
    imap: Arc<Watched>,
    caps: Capabilities,
    engine: Arc<SyncEngine>,
}

/// FNV-1a of the account id: the deterministic backoff seed.
fn seed_of(account: &AccountId) -> u64 {
    account
        .as_str()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// The per-account actor. Build it with [`AccountActor::new`], keep an
/// [`AccountActor::handle`], then [`AccountActor::spawn`] it (or `.await` [`AccountActor::run`]).
///
/// The task ends on [`ActorCommand::Shutdown`] or when every [`ActorHandle`] is dropped.
pub struct AccountActor {
    ctx: AccountContext,
    connector: Arc<dyn ImapConnector>,
    smtp: Arc<dyn SmtpPort>,
    ops: OpExecutor,
    outbox: Outbox,
    rx: async_channel::Receiver<ActorCommand>,
    /// Weak, so the actor's own copy never keeps its channel open.
    me: WeakActorHandle,
    /// Strong handle given out by [`AccountActor::handle`] until the actor runs.
    initial: Option<ActorHandle>,
    conn: Conn,
    session: Option<Session>,
    backoff: Backoff,
    reported: Option<Connectivity>,
    /// Last non-retryable connect error reported as `SyncFailed` (reported once).
    reported_error: Option<String>,
    backfill: bool,
    indexing: bool,
    index_paused: bool,
    pause: PauseGate,
    next_poll: Option<Timestamp>,
    idle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AccountActor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountActor")
            .field("account", &self.ctx.account.id)
            .field("conn", &self.conn)
            .finish_non_exhaustive()
    }
}

impl AccountActor {
    /// An actor for the account in `ctx`: IMAP sessions come from `connector`, mail goes out
    /// through `smtp`, the outbox persists to `outbox`. Nothing runs until it is spawned.
    pub fn new(
        ctx: AccountContext,
        connector: Arc<dyn ImapConnector>,
        smtp: Arc<dyn SmtpPort>,
        outbox: Arc<dyn OutboxStore>,
    ) -> Self {
        let (tx, rx) = async_channel::unbounded();
        let tickets = Tickets::default();
        let account = ctx.account.id.clone();
        let me = WeakActorHandle {
            account: account.clone(),
            tx: tx.downgrade(),
            tickets: Arc::clone(&tickets),
        };
        let initial = ActorHandle {
            account: account.clone(),
            tx,
            tickets,
        };
        let backoff = Backoff::new(
            ctx.settings.reconnect_base,
            ctx.settings.reconnect_max,
            seed_of(&account),
        );
        Self {
            ops: OpExecutor::new(ctx.clone()),
            outbox: Outbox::new(ctx.clone(), outbox),
            pause: ctx.pause.clone(),
            ctx,
            connector,
            smtp,
            rx,
            me,
            initial: Some(initial),
            conn: Conn::Connecting,
            session: None,
            backoff,
            reported: None,
            reported_error: None,
            backfill: false,
            indexing: false,
            index_paused: false,
            next_poll: None,
            idle: None,
        }
    }

    /// A handle for sending commands. Take at least one before spawning: the actor stops
    /// when every handle is gone.
    pub fn handle(&self) -> ActorHandle {
        // `run` consumes the actor, so `initial` is always present while this can be called.
        self.initial
            .clone()
            .expect("the strong handle lives until run()")
    }

    /// Spawn [`AccountActor::run`] on the current tokio runtime.
    pub fn spawn(self) -> JoinHandle<()> {
        tokio::spawn(self.run())
    }

    /// The actor loop; returns after [`ActorCommand::Shutdown`] or when every handle is
    /// dropped. Restores the account's outbox first, then connects.
    pub async fn run(mut self) {
        self.initial = None;
        match self.outbox.restore().await {
            Ok(0) => {}
            Ok(n) => tracing::info!(account = %self.ctx.account.id, n, "outbox restored"),
            Err(e) => {
                tracing::warn!(account = %self.ctx.account.id, error = %e, "outbox restore failed");
            }
        }
        loop {
            if self.conn == Conn::Connecting {
                self.connect().await;
                continue;
            }
            let wake = self.next_wakeup();
            let clock = Arc::clone(&self.ctx.clock);
            let timer = async move {
                match wake {
                    Some(at) => sleep_until(clock.as_ref(), at).await,
                    None => std::future::pending().await,
                }
            };
            let engine = self.engine();
            let online = engine.is_some();
            let background = online && (self.backfill || (self.indexing && !self.index_paused));
            let wait_resume = online && self.indexing && self.index_paused;
            tokio::select! {
                biased;
                cmd = self.rx.recv() => {
                    let Ok(cmd) = cmd else { break };
                    if !self.command(cmd).await {
                        break;
                    }
                }
                () = timer => self.on_timer().await,
                () = self.pause.wait_until_resumed(), if wait_resume => self.index_paused = false,
                () = std::future::ready(()), if background => {
                    if let Some(engine) = engine {
                        self.background_step(&engine).await;
                    }
                }
            }
        }
        if let Some(task) = self.idle.take() {
            task.abort();
            let _ = task.await;
        }
        tracing::debug!(account = %self.ctx.account.id, "actor stopped");
    }

    // ------------------------------------------------------------ plumbing ----

    fn now(&self) -> Timestamp {
        self.ctx.clock.now()
    }

    fn emit(&self, action: Action) {
        self.ctx.events.emit(action);
    }

    fn engine(&self) -> Option<Arc<SyncEngine>> {
        self.session.as_ref().map(|s| Arc::clone(&s.engine))
    }

    fn take_ticket(&self, key: &SyncKey) -> Option<bool> {
        lock(&self.me.tickets).remove(key)
    }

    fn report(&mut self, state: Connectivity) {
        if self.reported != Some(state) {
            self.reported = Some(state);
            self.emit(Action::ConnectivityChanged {
                account: self.ctx.account.id.clone(),
                state,
            });
        }
    }

    /// Earliest timer of the current state (never called while `Connecting`).
    fn next_wakeup(&self) -> Option<Timestamp> {
        match self.conn {
            Conn::Backoff { until } => return Some(until),
            Conn::NeedsCredentials => return None,
            _ => {}
        }
        [
            self.ops.next_wakeup(),
            self.outbox.next_wakeup(),
            self.next_poll,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Drop the session when a reconnect-worthy error went through it. True if it did.
    fn check_fault(&mut self) -> bool {
        let fault = self.session.as_ref().and_then(|s| s.imap.take_fault());
        match fault {
            Some(e) => {
                tracing::info!(account = %self.ctx.account.id, error = %e, "IMAP session lost");
                self.go_offline();
                true
            }
            None => false,
        }
    }

    fn go_offline(&mut self) {
        self.session = None;
        self.backfill = false;
        self.indexing = false;
        self.index_paused = false;
        self.next_poll = None;
        let delay = self.backoff.next_delay();
        self.conn = Conn::Backoff {
            until: self.now().plus_millis(millis(delay)),
        };
        tracing::debug!(account = %self.ctx.account.id, ?delay, "reconnecting later");
        self.report(Connectivity::Offline);
    }

    // ---------------------------------------------------------- connection ----

    async fn connect(&mut self) {
        let imap = match self.connector.connect().await {
            Ok(s) => Arc::new(Watched::new(s)),
            Err(e) => return self.connect_failed(&e),
        };
        let caps = match imap.capabilities().await {
            Ok(c) => c,
            Err(e) => return self.connect_failed(&e),
        };
        let engine = Arc::new(SyncEngine::new(
            self.ctx.clone(),
            Arc::clone(&imap) as Arc<dyn ImapPort>,
            caps,
        ));
        self.session = Some(Session {
            imap,
            caps,
            engine: Arc::clone(&engine),
        });
        self.conn = Conn::Online;
        self.reported_error = None;
        self.report(Connectivity::Online);

        // The connect sync serves every full-sync request queued so far, and (through the
        // ticket held while it runs) the ones arriving meanwhile.
        let new_mail = self.take_ticket(&None).unwrap_or(false);
        lock(&self.me.tickets).insert(None, false);
        self.sync(&engine, None, new_mail).await;
        self.take_ticket(&None);
        if self.session.is_some() {
            // Only a session that survived its first sync counts as a success. Resetting at
            // login would make a message that kills the connection (an unparsable reply, say)
            // reconnect after about a second, forever.
            self.backoff.reset();
            self.start_idle(caps).await;
            self.schedule_poll();
        }
    }

    fn connect_failed(&mut self, e: &PortError) {
        tracing::info!(account = %self.ctx.account.id, error = %e, "connect failed");
        if !e.is_retryable() {
            let msg = e.to_string();
            if self.reported_error.as_deref() != Some(msg.as_str()) {
                self.emit(Action::SyncFailed {
                    account: self.ctx.account.id.clone(),
                    error: msg.clone(),
                });
                self.reported_error = Some(msg);
            }
        }
        if matches!(e, PortError::Auth(_)) {
            self.go_offline();
            // Replace the backoff `go_offline` just armed: no automatic retry.
            self.conn = Conn::NeedsCredentials;
            return;
        }
        self.go_offline();
    }

    /// Path of the Inbox: the account override, else the folder with the Inbox role, else
    /// `INBOX`.
    async fn inbox_path(&self) -> String {
        let repo = Arc::clone(&self.ctx.repo);
        let account = self.ctx.account.clone();
        let found = blocking(move || {
            let boxes = repo.mailboxes(&account.id)?;
            Ok(crate::ops::role_path(&account, &boxes, MailboxRole::Inbox))
        })
        .await;
        found.ok().flatten().unwrap_or_else(|| "INBOX".to_owned())
    }

    async fn start_idle(&mut self, caps: Capabilities) {
        let running = self.idle.as_ref().is_some_and(|t| !t.is_finished());
        if running || !self.ctx.settings.idle || !caps.idle {
            return;
        }
        let path = self.inbox_path().await;
        self.idle = Some(tokio::spawn(idle::run(
            Arc::clone(&self.connector),
            path,
            self.ctx.settings.clone(),
            self.me.clone(),
            seed_of(&self.ctx.account.id),
        )));
    }

    /// Without an IDLE task, plan the next poll.
    fn schedule_poll(&mut self) {
        self.next_poll = match &self.idle {
            Some(_) => None,
            None => Some(self.now().plus_millis(millis(POLL_INTERVAL))),
        };
    }

    // ------------------------------------------------------------- the loop ----

    /// Handle one command; `false` means stop.
    async fn command(&mut self, cmd: ActorCommand) -> bool {
        match cmd {
            // An explicit refresh is the user's way to say the credentials were fixed.
            ActorCommand::Sync { .. } | ActorCommand::SyncMailbox { .. }
                if self.conn == Conn::NeedsCredentials =>
            {
                self.backoff.reset();
                self.conn = Conn::Connecting;
            }
            ActorCommand::Sync { new_mail } => self.requested_sync(None, new_mail).await,
            ActorCommand::SyncMailbox { path, new_mail } => {
                self.requested_sync(Some(path), new_mail).await;
            }
            ActorCommand::FetchBody(id) => self.fetch_body(id).await,
            ActorCommand::Enqueue(op) => {
                if let Err(e) = self.ops.enqueue(op).await {
                    tracing::warn!(error = %e, "could not persist op");
                }
            }
            ActorCommand::Release(id) => self.ops.release(id),
            ActorCommand::Cancel(id) => {
                if let Err(e) = self.ops.cancel(id).await {
                    tracing::warn!(error = %e, "could not remove op");
                }
            }
            ActorCommand::Restore(ops) => self.ops.restore(ops),
            ActorCommand::Send { id, draft } => {
                if let Err(e) = self.outbox.submit(id, *draft).await {
                    tracing::warn!(error = %e, "could not persist outgoing message");
                }
            }
            ActorCommand::SaveDraft(draft) => self.save_draft(*draft).await,
            ActorCommand::Shutdown => return false,
        }
        true
    }

    /// A timer of [`AccountActor::next_wakeup`] fired: the backoff delay is over, or (online)
    /// a poll, an op or an outbox item is due.
    async fn on_timer(&mut self) {
        if let Conn::Backoff { .. } = self.conn {
            self.conn = Conn::Connecting;
            return;
        }
        if self.next_poll.is_some_and(|t| t <= self.now()) {
            self.next_poll = None;
            if let Some(engine) = self.engine() {
                self.sync(&engine, None, true).await;
            }
        }
        if let Some(session) = self.session.clone() {
            self.run_due(&session).await;
        }
    }

    async fn requested_sync(&mut self, key: SyncKey, new_mail: bool) {
        // No ticket: a sync since the request (the connect sync) already served it.
        let Some(queued) = self.take_ticket(&key) else {
            return;
        };
        let Some(engine) = self.engine() else {
            tracing::debug!(account = %self.ctx.account.id, "offline: sync deferred to the reconnect");
            return;
        };
        self.sync(&engine, key.as_deref(), queued || new_mail).await;
    }

    async fn sync(&mut self, engine: &SyncEngine, path: Option<&str>, new_mail: bool) {
        let result = match path {
            None => engine.sync_all(new_mail).await.map(drop),
            Some(p) => engine.sync_mailbox(p, new_mail).await.map(drop),
        };
        if self.check_fault() {
            return;
        }
        if let Err(e) = result {
            self.emit(Action::SyncFailed {
                account: self.ctx.account.id.clone(),
                error: e.to_string(),
            });
        }
        self.backfill = true;
        self.indexing = true;
        if path.is_none() {
            self.schedule_poll();
        }
    }

    async fn run_due(&mut self, s: &Session) {
        self.ops.run_due(s.imap.as_ref(), &s.caps).await;
        if self.check_fault() {
            return;
        }
        let imap: &dyn ImapPort = s.imap.as_ref();
        self.outbox
            .run_due(self.smtp.as_ref(), Some(imap), Some(&s.caps))
            .await;
        self.check_fault();
    }

    /// `APPEND` an unfinished message to the Drafts folder with `\\Draft` (and `\\Seen`).
    /// Fire and forget: without a session, a Drafts folder or when the server refuses, the
    /// problem is logged and nothing is retried (the app keeps its local copy).
    async fn save_draft(&mut self, draft: Draft) {
        let Some(imap) = self.session.as_ref().map(|s| Arc::clone(&s.imap)) else {
            tracing::warn!(account = %self.ctx.account.id, "offline: draft not saved to Drafts");
            return;
        };
        let repo = self.ctx.repo.clone();
        let account = self.ctx.account.id.clone();
        let Ok(mailboxes) = blocking(move || repo.mailboxes(&account)).await else {
            tracing::warn!("could not look up the Drafts folder");
            return;
        };
        let Some(path) = crate::ops::role_path(&self.ctx.account, &mailboxes, MailboxRole::Drafts)
        else {
            tracing::warn!(account = %self.ctx.account.id, "no Drafts folder: draft not saved");
            return;
        };
        let now = self.now();
        let domain = draft
            .from
            .email
            .rsplit_once('@')
            .map_or("localhost", |(_, d)| d);
        let unique = format!("draft.{}.{}", self.ctx.account.id, now.as_millis());
        let raw = match tailbox_mime::build_draft_message(&draft, domain, now, &unique) {
            Ok(raw) => raw,
            Err(e) => {
                tracing::warn!(error = %e, "draft cannot be built");
                return;
            }
        };
        let flags = tailbox_core::Flags::SEEN | tailbox_core::Flags::DRAFT;
        if let Err(e) = imap.append(&path, flags, &raw).await {
            tracing::warn!(error = %e, "APPEND to Drafts failed");
        }
        self.check_fault();
    }

    async fn fetch_body(&mut self, id: MessageId) {
        let result = match self.engine() {
            Some(engine) => {
                let r = engine.fetch_body(&id).await;
                self.check_fault();
                r
            }
            None => self.cached_body(&id).await,
        };
        self.emit(match result {
            Ok(parsed) => Action::BodyFetched(id, Box::new(parsed)),
            Err(e) => Action::BodyFailed(id, e.to_string()),
        });
    }

    /// Offline body lookup: the cache only.
    async fn cached_body(&self, id: &MessageId) -> PortResult<ParsedMessage> {
        let cache = Arc::clone(&self.ctx.cache);
        let key = id.clone();
        match blocking(move || cache.get(&key)).await {
            Ok(Some(raw)) => tailbox_mime::parse_message(&raw)
                .map_err(|e| PortError::Permanent(format!("cannot parse message: {e}"))),
            Ok(None) | Err(_) => Err(PortError::Offline(
                "the account is offline and the message is not cached".into(),
            )),
        }
    }

    async fn background_step(&mut self, engine: &SyncEngine) {
        if self.backfill {
            let r = engine.backfill_step().await;
            if self.check_fault() {
                return;
            }
            self.backfill = r.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "back-fill stopped until the next sync");
                false
            });
            return;
        }
        let r = engine.index_step().await;
        if self.check_fault() {
            return;
        }
        match r {
            Ok(IndexStep::Indexed { .. }) => {}
            Ok(IndexStep::Paused) => self.index_paused = true,
            Ok(IndexStep::Done) => self.indexing = false,
            Err(e) => {
                tracing::warn!(error = %e, "indexing stopped until the next sync");
                self.indexing = false;
            }
        }
    }
}
