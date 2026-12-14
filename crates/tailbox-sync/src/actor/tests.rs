//! Actor tests over the in-memory fakes, in paused tokio time. Also home of the helpers the
//! runtime tests share (`Events`, `Recording`, `raw`).

#![allow(
    clippy::assert_is_empty,
    reason = "`assert!(x.is_empty())` reads better for command logs and event lists"
)]

use super::*;
use crate::outbox::MemoryOutbox;
use crate::testing::{FakeConnector, TestEnv};
use crate::time::{TokioClock, sleep, timeout};
use async_trait::async_trait;
use std::sync::Mutex;
use tailbox_core::{Address, BodyCache, Clock, Flags, OpKind};

// ------------------------------------------------------------------ helpers ----

/// A small message with a unique subject.
pub(crate) fn raw(n: u32) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>\r\n\
         Subject: Message {n}\r\nDate: Tue, 14 Nov 2023 22:13:{:02} +0000\r\n\r\n\
         Body word{n} here.\r\n",
        n % 60
    )
    .into_bytes()
}

/// Add `n` messages to INBOX.
pub(crate) fn fill_inbox(env: &TestEnv, n: u32) {
    for _ in 0..n {
        let next = env.imap.uids("INBOX").last().map_or(1, |u| u + 1);
        env.imap.add_message("INBOX", &raw(next), Flags::EMPTY);
    }
}

pub(crate) fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

pub(crate) fn mins(n: u64) -> Duration {
    Duration::from_secs(60 * n)
}

/// Collects the events of a receiver; waits for specific ones in virtual time.
#[derive(Debug)]
pub(crate) struct Events {
    rx: async_channel::Receiver<Action>,
    /// Every event received so far.
    pub(crate) seen: Vec<Action>,
}

impl Events {
    pub(crate) fn new(rx: async_channel::Receiver<Action>) -> Self {
        Self {
            rx,
            seen: Vec::new(),
        }
    }

    /// Wait (at most 3 virtual hours) for an event matching `pred`; panics otherwise.
    pub(crate) async fn wait_for(&mut self, what: &str, pred: impl Fn(&Action) -> bool) -> Action {
        let rx = self.rx.clone();
        let seen = &mut self.seen;
        let found = timeout(Duration::from_secs(3 * 3600), async {
            while let Ok(a) = rx.recv().await {
                seen.push(a.clone());
                if pred(&a) {
                    return Some(a);
                }
            }
            None
        })
        .await
        .flatten();
        found.unwrap_or_else(|| panic!("no event `{what}`; seen: {:#?}", self.seen))
    }

    /// Let `d` of virtual time pass, then collect what arrived.
    pub(crate) async fn settle(&mut self, d: Duration) {
        sleep(d).await;
        self.drain();
    }

    pub(crate) fn drain(&mut self) {
        while let Ok(a) = self.rx.try_recv() {
            self.seen.push(a);
        }
    }

    pub(crate) fn count(&self, pred: impl Fn(&Action) -> bool) -> usize {
        self.seen.iter().filter(|a| pred(a)).count()
    }

    /// True once every sender is gone and the channel is empty.
    pub(crate) fn is_closed(&self) -> bool {
        self.rx.is_closed() && self.rx.is_empty()
    }
}

pub(crate) fn is_conn(a: &Action, state: Connectivity) -> bool {
    matches!(a, Action::ConnectivityChanged { state: s, .. } if *s == state)
}

pub(crate) fn is_synced(a: &Action, mailbox: &str) -> bool {
    matches!(a, Action::HeadersSynced { mailbox: m, .. } if m == mailbox)
}

/// Connector that records the clock time of every `connect` attempt (failed ones too).
#[derive(Debug, Clone)]
pub(crate) struct Recording {
    pub(crate) inner: FakeConnector,
    clock: TokioClock,
    times: Arc<Mutex<Vec<Timestamp>>>,
}

impl Recording {
    pub(crate) fn new(env: &TestEnv) -> Self {
        Self {
            inner: env.connector.clone(),
            clock: env.clock,
            times: Arc::default(),
        }
    }

    /// Times of the connect attempts, in ms since `start`.
    pub(crate) fn attempts_since(&self, start: Timestamp) -> Vec<i64> {
        self.times
            .lock()
            .unwrap()
            .iter()
            .map(|t| t.as_millis() - start.as_millis())
            .collect()
    }
}

#[async_trait]
impl ImapConnector for Recording {
    async fn connect(&self) -> PortResult<Arc<dyn ImapPort>> {
        self.times.lock().unwrap().push(self.clock.now());
        self.inner.connect().await
    }

    async fn connect_idle(&self, path: &str) -> PortResult<Box<dyn crate::connect::IdleSession>> {
        self.inner.connect_idle(path).await
    }
}

/// Commands of the fake server that start with `prefix`.
pub(crate) fn cmds(env: &TestEnv, prefix: &str) -> Vec<String> {
    env.imap
        .commands()
        .into_iter()
        .filter(|c| c.starts_with(prefix))
        .collect()
}

/// An actor over `env` (with `connector`), spawned; returns its handle, task and events.
fn spawn_with(
    env: &TestEnv,
    connector: Arc<dyn ImapConnector>,
) -> (ActorHandle, JoinHandle<()>, Events) {
    let actor = AccountActor::new(
        env.ctx(),
        connector,
        Arc::new(env.smtp.clone()),
        Arc::new(MemoryOutbox::default()),
    );
    assert!(format!("{actor:?}").contains("acc"));
    let handle = actor.handle();
    (handle, actor.spawn(), Events::new(env.rx.clone()))
}

fn spawn(env: &TestEnv) -> (ActorHandle, JoinHandle<()>, Events) {
    spawn_with(env, Arc::new(env.connector.clone()))
}

fn inbox_id(env: &TestEnv, uid: u32) -> MessageId {
    MessageId::new(env.account.id.clone(), "INBOX", 1, uid)
}

fn op(env: &TestEnv, id: u64, kind: OpKind, uid: u32) -> PendingOp {
    PendingOp {
        id: OpId(id),
        kind,
        targets: vec![inbox_id(env, uid)],
        not_before: env.clock.now().plus_millis(5_000),
        attempts: 0,
    }
}

// -------------------------------------------------------------------- tests ----

#[tokio::test(start_paused = true)]
async fn queued_full_syncs_are_served_by_the_connect_sync() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    let actor = AccountActor::new(
        env.ctx(),
        Arc::new(env.connector.clone()),
        Arc::new(env.smtp.clone()),
        Arc::new(MemoryOutbox::default()),
    );
    let h = actor.handle();
    assert_eq!(h.account(), &env.account.id);
    for _ in 0..3 {
        assert!(h.send(ActorCommand::Sync { new_mail: false }));
    }
    let task = actor.spawn();
    let mut ev = Events::new(env.rx.clone());
    ev.wait_for("inbox synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(100)).await;
    assert_eq!(cmds(&env, "LIST").len(), 1, "one full sync only");

    // Two quick requests for one folder: one sync.
    env.imap.clear_commands();
    assert!(h.send(ActorCommand::SyncMailbox {
        path: "INBOX".into(),
        new_mail: false
    }));
    assert!(h.send(ActorCommand::SyncMailbox {
        path: "INBOX".into(),
        new_mail: true
    }));
    ev.settle(ms(100)).await;
    assert_eq!(cmds(&env, "SELECT INBOX").len(), 1);

    assert!(h.send(ActorCommand::Shutdown));
    task.await.unwrap();
    assert!(h.is_closed());
    assert!(!h.send(ActorCommand::Sync { new_mail: false }));
    assert!(!h.send(ActorCommand::Release(OpId(1))));
}

#[tokio::test(start_paused = true)]
async fn polls_without_idle_and_reports_new_mail() {
    let mut env = TestEnv::new();
    env.settings.idle = false;
    fill_inbox(&env, 1);
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("first sync", |a| is_synced(a, "INBOX")).await;
    ev.settle(mins(1)).await;
    fill_inbox(&env, 1);
    let a = ev
        .wait_for("poll", |a| {
            matches!(a, Action::HeadersSynced { new_mail: true, .. })
        })
        .await;
    let Action::HeadersSynced { messages, .. } = a else {
        unreachable!()
    };
    assert_eq!(messages.len(), 1);
    assert_eq!(cmds(&env, "LIST").len(), 2);
    assert!(env.connector.probe().calls().iter().all(|c| c == "CONNECT"));
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn server_without_idle_is_polled() {
    let env = TestEnv::new();
    let mut caps = env.imap.capabilities().await.unwrap();
    caps.idle = false;
    env.imap.set_capabilities(caps);
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    ev.settle(POLL_INTERVAL + mins(1)).await;
    assert_eq!(cmds(&env, "LIST").len(), 2);
    assert_eq!(env.connector.probe().calls(), ["CONNECT"]);
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn auth_failure_is_reported_once_and_not_retried_until_a_sync_is_requested() {
    let env = TestEnv::new();
    env.connector
        .probe()
        .fail_always(PortError::Auth("bad password".into()));
    let rec = Recording::new(&env);
    let (h, task, mut ev) = spawn_with(&env, Arc::new(rec.clone()));
    ev.settle(mins(30)).await;
    // One login attempt, however long we wait.
    assert_eq!(rec.attempts_since(env.clock.now()).len(), 1);
    let failed = |a: &Action| matches!(a, Action::SyncFailed { error, .. } if error.contains("bad password"));
    assert_eq!(ev.count(failed), 1);
    assert_eq!(ev.count(|a| is_conn(a, Connectivity::Offline)), 1);
    // The user fixed the password and refreshes.
    env.connector.probe().clear_failures();
    h.send(ActorCommand::Sync { new_mail: false });
    ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn non_retryable_sync_error_keeps_the_session() {
    let env = TestEnv::new();
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(100)).await;
    env.imap
        .fail_next(PortError::Permanent("LIST refused".into()));
    h.send(ActorCommand::Sync { new_mail: false });
    ev.wait_for("sync failed", |a| matches!(a, Action::SyncFailed { .. }))
        .await;
    ev.settle(Duration::from_secs(5)).await;
    assert_eq!(ev.count(|a| is_conn(a, Connectivity::Offline)), 0);
    assert_eq!(env.connector.probe().calls()[0], "CONNECT");
    assert_eq!(
        env.connector
            .probe()
            .calls()
            .iter()
            .filter(|c| *c == "CONNECT")
            .count(),
        1
    );
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn failing_capability_after_connect_backs_off() {
    let env = TestEnv::new();
    env.imap.fail_next(PortError::Offline("dropped".into()));
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    assert_eq!(ev.count(|a| matches!(a, Action::SyncFailed { .. })), 0);
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn offline_op_failure_reconnects_and_retries() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(100)).await;
    h.send(ActorCommand::Enqueue(op(&env, 1, OpKind::Star(true), 1)));
    ev.settle(Duration::from_secs(5)).await;
    env.imap.fail_next(PortError::Offline("gone".into()));
    h.send(ActorCommand::Release(OpId(1)));
    ev.wait_for("retryable failure", |a| {
        matches!(
            a,
            Action::OpFailed {
                retryable: true,
                ..
            }
        )
    })
    .await;
    ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    ev.wait_for("online again", |a| is_conn(a, Connectivity::Online))
        .await;
    ev.wait_for("op done", |a| matches!(a, Action::OpSucceeded(OpId(1))))
        .await;
    assert_eq!(cmds(&env, "STORE").len(), 1);
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn offline_append_after_send_reconnects() {
    let env = TestEnv::new();
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(100)).await;
    env.imap.fail_next(PortError::Offline("gone".into()));
    let draft = Draft {
        from: Address::new("acc@example.com"),
        to: vec![Address::new("bob@example.org")],
        subject: "Hi".into(),
        body: "Hello".into(),
        ..Draft::default()
    };
    h.send(ActorCommand::Send {
        id: SendId(4),
        draft: Box::new(draft),
    });
    ev.wait_for("sent", |a| matches!(a, Action::SendFinished(SendId(4))))
        .await;
    ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    assert_eq!(env.smtp.sent().len(), 1);
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn offline_body_fetch_uses_the_cache() {
    let env = TestEnv::new();
    env.connector.probe().set_offline(true);
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    let cached = inbox_id(&env, 1);
    env.cache.put(&cached, &raw(1)).unwrap();
    h.send(ActorCommand::FetchBody(cached.clone()));
    let got = ev
        .wait_for("cached body", |a| matches!(a, Action::BodyFetched(..)))
        .await;
    let Action::BodyFetched(id, parsed) = got else {
        unreachable!()
    };
    assert_eq!(id, cached);
    assert_eq!(parsed.subject, "Message 1");
    h.send(ActorCommand::FetchBody(inbox_id(&env, 2)));
    let failed = ev
        .wait_for("not cached", |a| matches!(a, Action::BodyFailed(..)))
        .await;
    assert!(matches!(failed, Action::BodyFailed(_, e) if e.contains("not cached")));
    // Syncs while offline are dropped (the reconnect syncs anyway).
    h.send(ActorCommand::Sync { new_mail: false });
    ev.settle(ms(10)).await;
    assert!(env.imap.commands().is_empty());
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn backfill_runs_after_the_first_screenful() {
    let mut env = TestEnv::new();
    env.settings.initial_headers = 2;
    env.settings.header_batch = 2;
    fill_inbox(&env, 5);
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("backfill complete", |a| {
        matches!(a, Action::HeadersSynced { mailbox, end_reached: true, .. } if mailbox == "INBOX")
    })
    .await;
    assert_eq!(
        ev.count(|a| matches!(a, Action::HeadersSynced { mailbox, .. } if mailbox == "INBOX")),
        3
    );
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn background_errors_stop_until_the_next_sync() {
    let mut env = TestEnv::new();
    env.settings.initial_headers = 1;
    fill_inbox(&env, 3);
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    // The connect sync: LIST, then SELECT/SEARCH/FETCH per folder; then back-fill FETCH.
    // Fail the first back-fill fetch permanently, then the first index text fetch.
    ev.wait_for("first sync", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(500)).await;
    assert!(
        ev.count(|a| matches!(a, Action::IndexProgress { done, total, .. } if done == total)) >= 1
    );
    // A permanent failure of a sync's back-fill or index does not reconnect.
    fill_inbox(&env, 3);
    env.repo.fail_always(PortError::Storage("disk".into()));
    h.send(ActorCommand::Sync { new_mail: false });
    ev.wait_for("sync failed", |a| matches!(a, Action::SyncFailed { .. }))
        .await;
    ev.settle(Duration::from_secs(1)).await;
    env.repo.clear_failures();
    assert_eq!(ev.count(|a| is_conn(a, Connectivity::Offline)), 0);
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn dropping_every_handle_stops_the_actor_and_idle() {
    let env = TestEnv::new();
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(100)).await;
    assert!(
        env.connector
            .probe()
            .calls()
            .contains(&"CONNECT IDLE INBOX".to_owned())
    );
    drop(h);
    timeout(Duration::from_secs(1), task)
        .await
        .expect("actor stopped")
        .unwrap();
    let idles = env.connector.idle_probe().calls().len();
    sleep(mins(60)).await;
    assert_eq!(env.connector.idle_probe().calls().len(), idles);
}

#[tokio::test(start_paused = true)]
async fn idle_uses_the_inbox_override() {
    let mut env = TestEnv::new();
    env.imap.add_mailbox("Posteingang", None);
    env.account.special_folders = vec![(MailboxRole::Inbox, "Posteingang".into())];
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    ev.settle(ms(500)).await;
    assert!(
        env.connector
            .probe()
            .calls()
            .contains(&"CONNECT IDLE Posteingang".to_owned())
    );
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn idle_task_ends_when_the_actor_is_gone() {
    let env = TestEnv::new();
    let (tx, rx) = async_channel::unbounded::<ActorCommand>();
    let weak = WeakActorHandle {
        account: env.account.id.clone(),
        tx: tx.downgrade(),
        tickets: Tickets::default(),
    };
    let task = tokio::spawn(idle::run(
        Arc::new(env.connector.clone()),
        "INBOX".into(),
        env.settings.clone(),
        weak.clone(),
        1,
    ));
    env.connector.notify_idle();
    assert_eq!(
        rx.recv().await.unwrap(),
        ActorCommand::SyncMailbox {
            path: "INBOX".into(),
            new_mail: true
        }
    );
    drop(tx);
    assert!(weak.upgrade().is_none());
    // The next wake-up (a change or a time-out) notices and ends the task.
    env.connector.notify_idle();
    timeout(Duration::from_secs(1), task)
        .await
        .expect("idle task ended")
        .unwrap();

    // Same after a failed connect.
    let (tx, _rx) = async_channel::unbounded::<ActorCommand>();
    let weak = WeakActorHandle {
        account: env.account.id.clone(),
        tx: tx.downgrade(),
        tickets: Tickets::default(),
    };
    env.connector.probe().set_offline(true);
    let task = tokio::spawn(idle::run(
        Arc::new(env.connector.clone()),
        "INBOX".into(),
        env.settings.clone(),
        weak,
        1,
    ));
    sleep(Duration::from_secs(3)).await;
    drop(tx);
    timeout(Duration::from_secs(600), task)
        .await
        .expect("idle task ended")
        .unwrap();
}

#[test]
fn seeds_differ_per_account() {
    assert_ne!(seed_of(&AccountId::new("a")), seed_of(&AccountId::new("b")));
    assert_eq!(millis(Duration::from_secs(2)), 2000);
    assert_eq!(millis(Duration::MAX), i64::MAX);
}

/// An outbox store whose every call fails.
#[derive(Debug)]
struct BrokenOutbox;

impl OutboxStore for BrokenOutbox {
    fn save(&self, _: &crate::outbox::OutboxItem) -> PortResult<()> {
        Err(PortError::Storage("full".into()))
    }
    fn load(&self, _: &AccountId) -> PortResult<Vec<crate::outbox::OutboxItem>> {
        Err(PortError::Storage("full".into()))
    }
    fn remove(&self, _: SendId) -> PortResult<()> {
        Err(PortError::Storage("full".into()))
    }
}

#[tokio::test(start_paused = true)]
async fn storage_failures_are_logged_and_the_work_kept() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    env.connector.probe().set_offline(true);
    let actor = AccountActor::new(
        env.ctx(),
        Arc::new(env.connector.clone()),
        Arc::new(env.smtp.clone()),
        Arc::new(BrokenOutbox),
    );
    let h = actor.handle();
    let task = actor.spawn();
    let mut ev = Events::new(env.rx.clone());
    ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    env.repo.fail_next(PortError::Storage("locked".into()));
    h.send(ActorCommand::Enqueue(op(&env, 1, OpKind::Star(true), 1)));
    h.send(ActorCommand::Enqueue(op(&env, 2, OpKind::Star(true), 1)));
    ev.settle(ms(10)).await;
    env.repo.fail_next(PortError::Storage("locked".into()));
    h.send(ActorCommand::Cancel(OpId(2)));
    h.send(ActorCommand::Send {
        id: SendId(1),
        draft: Box::new(Draft {
            from: Address::new("acc@example.com"),
            to: vec![Address::new("bob@example.org")],
            ..Draft::default()
        }),
    });
    ev.settle(ms(10)).await;
    env.connector.probe().set_offline(false);
    h.send(ActorCommand::Release(OpId(1)));
    // Not persisted, still carried out; the cancel failed in storage but dropped op 2.
    ev.wait_for("op 1", |a| matches!(a, Action::OpSucceeded(OpId(1))))
        .await;
    ev.settle(Duration::from_secs(30)).await;
    assert_eq!(
        ev.count(|a| matches!(a, Action::SendFinished(SendId(1)))),
        1
    );
    assert_eq!(ev.count(|a| matches!(a, Action::OpSucceeded(OpId(2)))), 0);
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn outbox_is_restored_when_the_actor_starts() {
    let env = TestEnv::new();
    let store = MemoryOutbox::default();
    store
        .save(&crate::outbox::OutboxItem {
            id: SendId(9),
            account: env.account.id.clone(),
            draft: Draft {
                from: Address::new("acc@example.com"),
                to: vec![Address::new("bob@example.org")],
                ..Draft::default()
            },
            attempts: 1,
            sent_copy: None,
        })
        .unwrap();
    let actor = AccountActor::new(
        env.ctx(),
        Arc::new(env.connector.clone()),
        Arc::new(env.smtp.clone()),
        Arc::new(store.clone()),
    );
    let h = actor.handle();
    let task = actor.spawn();
    let mut ev = Events::new(env.rx.clone());
    ev.wait_for("replayed", |a| matches!(a, Action::SendFinished(SendId(9))))
        .await;
    // SendFinished precedes the APPEND stage; let it finish before checking the store.
    ev.settle(Duration::from_millis(10)).await;
    assert!(store.load(&env.account.id).unwrap().is_empty());
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn connection_lost_while_indexing_reconnects() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    env.pause.set_paused(true);
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(Duration::from_secs(1)).await;
    assert_eq!(ev.count(|a| matches!(a, Action::IndexProgress { .. })), 0);
    env.imap.set_offline(true);
    env.pause.set_paused(false);
    ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    env.imap.set_offline(false);
    ev.wait_for(
        "indexed after reconnect",
        |a| matches!(a, Action::IndexProgress { done, total, .. } if done == total),
    )
    .await;
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

fn draft_for_save() -> Draft {
    Draft {
        from: Address::new("acc@example.com"),
        subject: "Unfinished".into(),
        body: "half a thought".into(),
        ..Draft::default()
    }
}

#[tokio::test(start_paused = true)]
async fn save_draft_appends_to_drafts_with_the_draft_flag() {
    let env = TestEnv::new();
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(100)).await;
    h.send(ActorCommand::SaveDraft(Box::new(draft_for_save())));
    ev.settle(ms(100)).await;
    assert_eq!(cmds(&env, "APPEND"), vec!["APPEND Drafts \\Seen \\Draft"]);
    let raw = env.imap.raw_of("Drafts", 1).expect("stored");
    let text = String::from_utf8_lossy(&raw);
    assert!(text.contains("Subject: Unfinished"), "{text}");
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn save_draft_is_dropped_offline_or_when_the_server_refuses() {
    let env = TestEnv::new();
    let (h, task, mut ev) = spawn(&env);
    ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    ev.settle(ms(100)).await;
    // The server refuses: logged, no retry, the actor keeps running.
    env.imap.fail_next(PortError::Permanent("no".into()));
    h.send(ActorCommand::SaveDraft(Box::new(draft_for_save())));
    ev.settle(ms(100)).await;
    assert!(env.imap.raw_of("Drafts", 1).is_none());
    // A draft that cannot be built (bad sender) is dropped before the server sees it.
    let mut bad = draft_for_save();
    bad.from = Address::new("nonsense");
    h.send(ActorCommand::SaveDraft(Box::new(bad)));
    ev.settle(ms(100)).await;
    assert!(env.imap.raw_of("Drafts", 1).is_none());
    // The next one goes through.
    h.send(ActorCommand::SaveDraft(Box::new(draft_for_save())));
    ev.settle(ms(100)).await;
    assert!(env.imap.raw_of("Drafts", 1).is_some());
    h.send(ActorCommand::Shutdown);
    task.await.unwrap();
}
