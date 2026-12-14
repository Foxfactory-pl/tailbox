//! Runtime tests: the app-facing API end to end over the fakes, in paused tokio time.

#![allow(
    clippy::assert_is_empty,
    reason = "`assert!(x.is_empty())` reads better for command logs and event lists"
)]

use super::load_more::older_page;
use super::*;
use crate::actor::tests::{Events, Recording, cmds, fill_inbox, is_conn, is_synced, mins, ms, raw};
use crate::outbox::MemoryOutbox;
use crate::testing::{FakeConnector, TestEnv, test_account};
use crate::time::sleep;
use tailbox_core::state::{Connectivity, SendId, View};
use tailbox_core::testing::{FakeImap, FakeSmtp};
use tailbox_core::{
    Address, Clock, Draft, FeatureFlags, Flags, IndexDoc, Mailbox, MailboxRole, MessageId,
    MessageSummary, OpKind, PortError, Timestamp, parse_query,
};

struct Harness {
    env: TestEnv,
    rt: Option<SyncRuntime>,
    sync: SyncHandle,
    ev: Events,
}

fn deps(env: &TestEnv) -> RuntimeDeps {
    RuntimeDeps {
        repo: Arc::new(env.repo.clone()),
        index: Arc::new(env.index.clone()),
        cache: Arc::new(env.cache.clone()),
        clock: Arc::new(env.clock),
        outbox: Arc::new(MemoryOutbox::default()),
        settings: env.settings.clone(),
    }
}

fn wiring(env: &TestEnv) -> AccountWiring {
    AccountWiring {
        account: env.account.clone(),
        imap: Arc::new(env.connector.clone()),
        smtp: Arc::new(env.smtp.clone()),
    }
}

fn acc() -> AccountId {
    AccountId::new("acc")
}

fn inbox_id(uid: u32) -> MessageId {
    MessageId::new(acc(), "INBOX", 1, uid)
}

fn op(id: u64, kind: OpKind, uid: u32, now: Timestamp) -> PendingOp {
    PendingOp {
        id: OpId(id),
        kind,
        targets: vec![inbox_id(uid)],
        not_before: now.plus_millis(5_000),
        attempts: 0,
    }
}

fn draft(from: &str) -> Box<Draft> {
    Box::new(Draft {
        from: Address::new(from),
        to: vec![Address::new("bob@example.org")],
        subject: "Hello".into(),
        body: "Hi Bob".into(),
        ..Draft::default()
    })
}

fn is_restore(a: &Action) -> bool {
    matches!(a, Action::RestoreOps { .. })
}

impl Harness {
    fn start(env: TestEnv) -> Self {
        let (rt, rx) = SyncRuntime::start(deps(&env));
        let sync = rt.handle();
        assert!(format!("{rt:?} {sync:?}").contains("SyncHandle"));
        Self {
            env,
            rt: Some(rt),
            sync,
            ev: Events::new(rx),
        }
    }

    fn apply(&self, effect: Effect) {
        assert_eq!(self.sync.apply(effect), Ok(()));
    }

    /// Add the account and wait for its first INBOX sync.
    async fn online(&mut self) {
        self.sync.add_account(wiring(&self.env));
        self.ev
            .wait_for("online", |a| is_conn(a, Connectivity::Online))
            .await;
        self.ev
            .wait_for("inbox synced", |a| is_synced(a, "INBOX"))
            .await;
        self.ev.settle(ms(200)).await;
    }

    async fn shutdown(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown().await;
        }
    }
}

// ------------------------------------------------------------- end to end ----

#[tokio::test(start_paused = true)]
async fn first_sync_end_to_end_through_the_runtime() {
    let env = TestEnv::new();
    fill_inbox(&env, 3);
    let mut h = Harness::start(env);
    let first = h.ev.wait_for("restore", |_| true).await;
    assert_eq!(
        first,
        Action::RestoreOps {
            ops: vec![],
            next_op_id: 1
        }
    );
    // As after AccountsLoaded: add the account, then the reducer's Sync effect.
    h.sync.add_account(wiring(&h.env));
    h.apply(Effect::Sync(acc()));
    let a =
        h.ev.wait_for("inbox headers", |a| is_synced(a, "INBOX"))
            .await;
    let Action::HeadersSynced {
        account,
        messages,
        end_reached,
        new_mail,
        ..
    } = a
    else {
        unreachable!()
    };
    assert_eq!(account, acc());
    assert_eq!(messages.len(), 3);
    assert!(end_reached && !new_mail);
    assert_eq!(h.ev.count(|a| is_conn(a, Connectivity::Online)), 1);
    h.ev.settle(ms(500)).await;
    // The queued Sync was served by the connect sync: one LIST only.
    assert_eq!(cmds(&h.env, "LIST").len(), 1);
    // Later syncs are coalesced while one is queued.
    for _ in 0..3 {
        h.apply(Effect::Sync(acc()));
    }
    h.ev.settle(ms(500)).await;
    assert_eq!(cmds(&h.env, "LIST").len(), 2);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn undo_within_5s_sends_zero_imap_commands_through_the_runtime() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    let mut h = Harness::start(env);
    h.online().await;
    h.env.imap.clear_commands();
    let now = h.env.clock.now();
    h.apply(Effect::EnqueueOp(op(1, OpKind::Delete, 1, now)));
    h.ev.settle(ms(10)).await;
    assert_eq!(h.env.repo.pending_ops().unwrap().len(), 1, "persisted");
    h.ev.settle(Duration::from_secs(2)).await;
    h.apply(Effect::CancelOp(OpId(1)));
    // Past the undo window and the safety net (not_before + op_release_grace).
    h.ev.settle(Duration::from_secs(5 + 10 + 5)).await;
    let writes: Vec<String> = h
        .env
        .imap
        .commands()
        .into_iter()
        .filter(|c| {
            ["STORE", "MOVE", "COPY", "UID EXPUNGE"]
                .iter()
                .any(|p| c.starts_with(p))
        })
        .collect();
    assert!(writes.is_empty(), "{writes:?}");
    assert!(h.env.repo.pending_ops().unwrap().is_empty(), "op removed");
    assert_eq!(
        h.ev.count(|a| matches!(a, Action::OpSucceeded(_) | Action::OpFailed { .. })),
        0
    );
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn op_executes_after_execute_op() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    let mut h = Harness::start(env);
    h.online().await;
    let start = h.env.clock.now();
    h.apply(Effect::EnqueueOp(op(1, OpKind::Delete, 1, start)));
    h.ev.settle(Duration::from_secs(5)).await;
    assert!(cmds(&h.env, "MOVE").is_empty());
    h.apply(Effect::ExecuteOp(OpId(1)));
    h.ev.wait_for("op succeeded", |a| {
        matches!(a, Action::OpSucceeded(OpId(1)))
    })
    .await;
    assert!(h.env.clock.now().as_millis() - start.as_millis() < 6_000);
    assert_eq!(cmds(&h.env, "MOVE"), ["MOVE INBOX 1 -> Trash"]);
    assert!(h.env.repo.pending_ops().unwrap().is_empty());
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn restore_ops_emitted_at_start_and_restored_ops_run_after_connect() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    let restored = op(7, OpKind::MarkRead(true), 1, env.clock.now());
    env.repo.save_op(&restored).unwrap();
    let targetless = PendingOp {
        id: OpId(3),
        targets: vec![],
        ..restored.clone()
    };
    env.repo.save_op(&targetless).unwrap();
    let mut h = Harness::start(env);
    let first = h.ev.wait_for("restore", |_| true).await;
    assert_eq!(
        first,
        Action::RestoreOps {
            ops: vec![restored, targetless],
            next_op_id: 8
        }
    );
    // The op without targets is given up at once; the reducer cancels it.
    h.ev.wait_for("unusable op", |a| {
        matches!(
            a,
            Action::OpFailed {
                op: OpId(3),
                retryable: false,
                ..
            }
        )
    })
    .await;
    h.apply(Effect::CancelOp(OpId(3)));
    // Op 7's account is not there yet: ExecuteOp waits, nothing is reported.
    h.apply(Effect::ExecuteOp(OpId(7)));
    h.ev.settle(ms(100)).await;
    assert_eq!(h.ev.seen.len(), 2);
    h.sync.add_account(wiring(&h.env));
    h.ev.wait_for("restored op ran", |a| {
        matches!(a, Action::OpSucceeded(OpId(7)))
    })
    .await;
    assert_eq!(cmds(&h.env, "STORE"), ["STORE INBOX 1 +\\Seen"]);
    assert!(h.env.repo.pending_ops().unwrap().is_empty());
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn restore_survives_a_failing_repository() {
    let env = TestEnv::new();
    env.repo.fail_always(PortError::Storage("locked".into()));
    let mut h = Harness::start(env);
    let first = h.ev.wait_for("restore", |_| true).await;
    assert_eq!(
        first,
        Action::RestoreOps {
            ops: vec![],
            next_op_id: 1
        }
    );
    h.env.repo.clear_failures();
    h.shutdown().await;
}

// ------------------------------------------------------------ connectivity ----

#[tokio::test(start_paused = true)]
async fn offline_at_start_reconnects_with_growing_jittered_backoff() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    env.connector.probe().set_offline(true);
    let rec = Recording::new(&env);
    let start = env.clock.now();
    let mut h = Harness::start(env);
    h.sync.add_account(AccountWiring {
        imap: Arc::new(rec.clone()),
        ..wiring(&h.env)
    });
    h.ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    h.ev.settle(Duration::from_secs(40)).await;
    let times = rec.attempts_since(start);
    assert!(times.len() >= 5, "{times:?}");
    for (n, pair) in times.windows(2).enumerate() {
        let gap = pair[1] - pair[0];
        let cap = 1000_i64 << n;
        assert!(
            gap >= cap / 2 && gap <= cap,
            "attempt {n}: gap {gap} vs cap {cap}"
        );
    }
    // Jitter: the gaps are not exact powers of two.
    assert!(
        times
            .windows(2)
            .enumerate()
            .any(|(n, p)| p[1] - p[0] != 1000_i64 << n)
    );
    assert_eq!(h.ev.count(|a| is_conn(a, Connectivity::Offline)), 1);
    h.env.connector.probe().set_offline(false);
    h.ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    h.ev.wait_for("synced", |a| is_synced(a, "INBOX")).await;
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn connection_drop_mid_session_reconnects() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.online().await;
    h.env.imap.set_offline(true);
    h.apply(Effect::Sync(acc()));
    h.ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    h.ev.settle(Duration::from_secs(5)).await;
    h.env.imap.set_offline(false);
    h.ev.wait_for("online again", |a| is_conn(a, Connectivity::Online))
        .await;
    h.ev.settle(ms(200)).await;
    let connects = h.env.connector.probe().calls();
    assert!(connects.iter().filter(|c| *c == "CONNECT").count() >= 2);
    // Back online, the account syncs again.
    assert!(cmds(&h.env, "LIST").len() >= 2);
    h.shutdown().await;
}

// -------------------------------------------------------------------- IDLE ----

#[tokio::test(start_paused = true)]
async fn idle_changed_triggers_an_inbox_sync_with_new_mail() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    let mut h = Harness::start(env);
    h.online().await;
    h.env.imap.clear_commands();
    fill_inbox(&h.env, 1);
    h.env.connector.notify_idle();
    let a =
        h.ev.wait_for("new mail", |a| {
            matches!(a, Action::HeadersSynced { new_mail: true, .. })
        })
        .await;
    let Action::HeadersSynced {
        mailbox, messages, ..
    } = a
    else {
        unreachable!()
    };
    assert_eq!(mailbox, "INBOX");
    assert_eq!(messages.len(), 1);
    assert!(cmds(&h.env, "LIST").is_empty(), "only INBOX is synced");
    assert_eq!(cmds(&h.env, "SELECT"), ["SELECT INBOX"]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn idle_is_reissued_every_25_minutes() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.online().await;
    h.ev.settle(mins(51)).await;
    let idles = h.env.connector.idle_probe().calls();
    assert_eq!(idles.iter().filter(|c| *c == "IDLE INBOX").count(), 3);
    let connects = h.env.connector.probe().calls();
    assert_eq!(
        connects
            .iter()
            .filter(|c| *c == "CONNECT IDLE INBOX")
            .count(),
        1
    );
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn idle_session_error_reconnects_idle() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.sync.add_account(wiring(&h.env));
    h.ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    // The IDLE connection is opened after the connect sync: fail it once, then fail the
    // first IDLE wait of the next session.
    h.env
        .connector
        .probe()
        .fail_next(PortError::Offline("idle connect".into()));
    h.env
        .connector
        .idle_probe()
        .fail_next(PortError::Offline("idle dropped".into()));
    h.ev.settle(Duration::from_secs(10)).await;
    let connects = h.env.connector.probe().calls();
    assert_eq!(
        connects
            .iter()
            .filter(|c| *c == "CONNECT IDLE INBOX")
            .count(),
        2,
        "{connects:?}"
    );
    assert_eq!(h.env.connector.idle_probe().calls(), ["IDLE INBOX"]);
    // The command session was not affected.
    assert_eq!(h.ev.count(|a| is_conn(a, Connectivity::Offline)), 0);
    h.shutdown().await;
}

// ------------------------------------------------------------------ bodies ----

fn fetched(ev: &Events) -> Vec<MessageId> {
    ev.seen
        .iter()
        .filter_map(|a| match a {
            Action::BodyFetched(id, _) => Some(id.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_burst_of_body_fetches_fetches_only_the_last() {
    let env = TestEnv::new();
    fill_inbox(&env, 5);
    let mut h = Harness::start(env);
    h.online().await;
    // Holding an arrow key: a selection every 30 ms.
    for uid in 1..=5 {
        h.apply(Effect::FetchBody(inbox_id(uid)));
        h.ev.settle(ms(30)).await;
    }
    assert!(fetched(&h.ev).is_empty(), "nothing is fetched mid-burst");
    h.ev.settle(BODY_FETCH_DEBOUNCE).await;
    h.ev.settle(ms(200)).await;
    assert_eq!(fetched(&h.ev), [inbox_id(5)]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_single_body_fetch_goes_out_after_the_delay() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    let mut h = Harness::start(env);
    h.online().await;
    h.apply(Effect::FetchBody(inbox_id(2)));
    h.ev.settle(BODY_FETCH_DEBOUNCE - ms(10)).await;
    assert!(fetched(&h.ev).is_empty());
    h.ev.settle(ms(300)).await;
    assert_eq!(fetched(&h.ev), [inbox_id(2)]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn body_fetches_further_apart_than_the_window_both_go_out() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    let mut h = Harness::start(env);
    h.online().await;
    h.apply(Effect::FetchBody(inbox_id(1)));
    h.ev.settle(BODY_FETCH_DEBOUNCE + ms(300)).await;
    h.apply(Effect::FetchBody(inbox_id(2)));
    h.ev.settle(BODY_FETCH_DEBOUNCE + ms(300)).await;
    assert_eq!(fetched(&h.ev), [inbox_id(1), inbox_id(2)]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn unrelated_effects_do_not_extend_the_body_window() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    let mut h = Harness::start(env);
    h.online().await;
    h.apply(Effect::FetchBody(inbox_id(1)));
    h.ev.settle(ms(60)).await;
    h.apply(Effect::Sync(acc()));
    h.ev.settle(BODY_FETCH_DEBOUNCE - ms(60) + ms(300)).await;
    assert_eq!(fetched(&h.ev), [inbox_id(1)]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn fetch_body_success_and_failure() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    let mut h = Harness::start(env);
    h.online().await;
    h.apply(Effect::FetchBody(inbox_id(1)));
    let a =
        h.ev.wait_for("body", |a| matches!(a, Action::BodyFetched(..)))
            .await;
    assert!(
        matches!(&a, Action::BodyFetched(id, p) if *id == inbox_id(1) && p.subject == "Message 1")
    );
    h.apply(Effect::FetchBody(inbox_id(99)));
    let a =
        h.ev.wait_for("body failed", |a| matches!(a, Action::BodyFailed(..)))
            .await;
    assert!(
        matches!(&a, Action::BodyFailed(id, e) if *id == inbox_id(99) && e.contains("not found"))
    );
    assert_eq!(h.ev.count(|a| is_conn(a, Connectivity::Offline)), 0);
    h.shutdown().await;
}

// ----------------------------------------------------------------- sending ----

#[tokio::test(start_paused = true)]
async fn send_online_delivers_and_appends_to_sent() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.online().await;
    h.apply(Effect::Send {
        id: SendId(1),
        draft: draft("acc@example.com"),
    });
    h.ev.wait_for("sent", |a| matches!(a, Action::SendFinished(SendId(1))))
        .await;
    h.ev.settle(ms(100)).await;
    assert_eq!(h.env.smtp.sent().len(), 1);
    assert_eq!(cmds(&h.env, "APPEND"), ["APPEND Sent \\Seen"]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn save_draft_goes_to_the_accounts_drafts_folder() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.online().await;
    // An unknown account is dropped without a trace on the wire.
    h.apply(Effect::SaveDraft {
        account: AccountId::new("nobody"),
        draft: draft("acc@example.com"),
    });
    h.apply(Effect::SaveDraft {
        account: AccountId::new("acc"),
        draft: draft("acc@example.com"),
    });
    h.ev.settle(ms(200)).await;
    assert_eq!(cmds(&h.env, "APPEND"), ["APPEND Drafts \\Seen \\Draft"]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn send_offline_is_replayed_after_reconnect() {
    let env = TestEnv::new();
    env.connector.probe().set_offline(true);
    let mut h = Harness::start(env);
    h.sync.add_account(wiring(&h.env));
    h.ev.wait_for("offline", |a| is_conn(a, Connectivity::Offline))
        .await;
    h.apply(Effect::Send {
        id: SendId(2),
        draft: draft("acc@example.com"),
    });
    h.ev.settle(Duration::from_secs(3)).await;
    assert!(h.env.smtp.sent().is_empty(), "waits for the connection");
    h.env.connector.probe().set_offline(false);
    h.ev.wait_for("replayed", |a| matches!(a, Action::SendFinished(SendId(2))))
        .await;
    h.ev.settle(ms(100)).await;
    assert_eq!(h.env.smtp.sent().len(), 1);
    assert_eq!(cmds(&h.env, "APPEND"), ["APPEND Sent \\Seen"]);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn send_picks_the_account_by_sender_address() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    let other_imap = FakeImap::new();
    other_imap.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let other_smtp = FakeSmtp::new();
    let mut other = test_account();
    other.id = AccountId::new("b");
    other.email = "b@example.org".into();
    h.sync.add_account(wiring(&h.env));
    h.sync.add_account(AccountWiring {
        account: other,
        imap: Arc::new(FakeConnector::new(other_imap)),
        smtp: Arc::new(other_smtp.clone()),
    });
    h.ev.settle(ms(500)).await;
    h.apply(Effect::Send {
        id: SendId(1),
        draft: draft("B@Example.ORG"),
    });
    h.apply(Effect::Send {
        id: SendId(2),
        draft: draft("stranger@example.net"),
    });
    h.ev.settle(ms(500)).await;
    assert_eq!(other_smtp.sent().len(), 1, "matched case-insensitively");
    assert_eq!(h.env.smtp.sent().len(), 1, "unknown sender: first account");
    h.shutdown().await;
}

// ------------------------------------------------------- search, load more ----

#[tokio::test(start_paused = true)]
async fn run_search_answers_with_results_or_failure() {
    let env = TestEnv::new();
    let doc = IndexDoc {
        id: inbox_id(5),
        from: "alice@example.com".into(),
        to: "bob@example.com".into(),
        subject: "Quarterly report".into(),
        body: "numbers".into(),
        attachment_names: String::new(),
        date: Timestamp::from_secs(1_700_000_000),
        has_attachments: false,
    };
    tailbox_core::SearchIndex::index(&env.index, &doc).unwrap();
    let mut h = Harness::start(env);
    h.apply(Effect::RunSearch {
        query: parse_query("report"),
        text: "report".into(),
    });
    let a =
        h.ev.wait_for("results", |a| matches!(a, Action::SearchResults { .. }))
            .await;
    assert_eq!(
        a,
        Action::SearchResults {
            text: "report".into(),
            ids: vec![inbox_id(5)]
        }
    );
    let a =
        h.ev.wait_for("summaries", |a| matches!(a, Action::SearchSummaries { .. }))
            .await;
    assert!(matches!(a, Action::SearchSummaries { text, .. } if text == "report"));
    h.env.index.fail_next(PortError::Storage("corrupt".into()));
    h.apply(Effect::RunSearch {
        query: parse_query("x"),
        text: "x".into(),
    });
    let a =
        h.ev.wait_for("failure", |a| matches!(a, Action::SearchFailed { .. }))
            .await;
    assert!(
        matches!(a, Action::SearchFailed { text, error } if text == "x" && error.contains("corrupt"))
    );
    h.shutdown().await;
}

fn summary(account: &str, mailbox: &str, uid: u32, secs: i64) -> MessageSummary {
    MessageSummary {
        id: MessageId::new(AccountId::new(account), mailbox, 1, uid),
        from: None,
        to: Vec::new(),
        subject: format!("m{uid}"),
        date: Timestamp::from_secs(secs),
        flags: Flags::EMPTY,
        preview: String::new(),
        has_attachments: false,
        size: 1,
        thread_key: String::new(),
    }
}

/// `n` messages in `acc`/INBOX dated 1..=n s (uid = date), plus 3 in `b`/INBOX.
fn seed_repo(env: &TestEnv, n: u32) {
    use tailbox_core::MailRepository;
    env.repo
        .upsert_mailboxes(&[
            Mailbox::new(acc(), "INBOX", MailboxRole::Inbox),
            Mailbox::new(AccountId::new("b"), "INBOX", MailboxRole::Inbox),
        ])
        .unwrap();
    let mut rows: Vec<MessageSummary> = (1..=n)
        .map(|u| summary("acc", "INBOX", u, i64::from(u)))
        .collect();
    rows.extend((1..=3).map(|u| summary("b", "INBOX", u, 1000 + i64::from(u))));
    env.repo.upsert_messages(&rows).unwrap();
}

#[tokio::test(start_paused = true)]
async fn load_more_pages_a_folder_and_the_unified_inbox() {
    let env = TestEnv::new();
    seed_repo(&env, 120);
    let mut h = Harness::start(env);
    h.ev.wait_for("restore", is_restore).await;
    let view = View::mailbox(acc(), "INBOX");
    h.apply(Effect::LoadMore {
        view: view.clone(),
        before: None,
    });
    let a = h.ev.wait_for("page 1", is_page).await;
    let (v, rows, end) = page_rows(&a);
    assert_eq!(v, view);
    assert_eq!(uids(&rows), (71..=120).rev().collect::<Vec<_>>());
    assert!(!end);
    // Older than the last row (date 71 s): 71 again (same date), then 70..=21.
    h.apply(Effect::LoadMore {
        view: view.clone(),
        before: Some(Timestamp::from_secs(71)),
    });
    let a = h.ev.wait_for("page 2", is_page).await;
    let (_, rows, end) = page_rows(&a);
    assert_eq!(uids(&rows), (21..=71).rev().collect::<Vec<_>>());
    assert!(!end);
    h.apply(Effect::LoadMore {
        view,
        before: Some(Timestamp::from_secs(21)),
    });
    let a = h.ev.wait_for("page 3", is_page).await;
    let (_, rows, end) = page_rows(&a);
    assert_eq!(rows.len(), 21);
    assert!(end);

    // Unified: one event for the view, rows of every account, newest first.
    h.env.connector.probe().set_offline(true);
    h.sync.add_account(wiring(&h.env));
    h.ev.settle(ms(10)).await;
    let before = h.ev.seen.len();
    h.apply(Effect::LoadMore {
        view: View::Unified,
        before: Some(Timestamp::from_secs(10)),
    });
    h.ev.settle(ms(100)).await;
    let pages: Vec<_> = h.ev.seen[before..].iter().filter(|a| is_page(a)).collect();
    assert_eq!(pages.len(), 1);
    let (v, rows, end) = page_rows(pages[0]);
    assert_eq!(v, View::Unified);
    assert_eq!(uids(&rows), (1..=10).rev().collect::<Vec<_>>());
    assert!(end);
    let before = h.ev.seen.len();
    h.apply(Effect::LoadMore {
        view: View::Unified,
        before: None,
    });
    h.ev.settle(ms(100)).await;
    let pages: Vec<_> = h.ev.seen[before..].iter().filter(|a| is_page(a)).collect();
    assert_eq!(pages.len(), 1);
    let (_, rows, end) = page_rows(pages[0]);
    assert_eq!(rows.len(), 50);
    assert!(!end);
    assert!(rows.iter().any(|(a, _)| a == "acc") && rows.iter().any(|(a, _)| a == "b"));
    h.shutdown().await;
}

fn is_page(a: &Action) -> bool {
    matches!(a, Action::PageLoaded { .. })
}

/// View, `(account, uid)` rows and `end_reached` of a `PageLoaded`.
fn page_rows(a: &Action) -> (View, Vec<(String, u32)>, bool) {
    let Action::PageLoaded {
        view,
        messages,
        end_reached,
    } = a
    else {
        panic!("not PageLoaded: {a:?}")
    };
    let rows = messages
        .iter()
        .map(|m| (m.id.account.to_string(), m.id.uid))
        .collect();
    (view.clone(), rows, *end_reached)
}

fn uids(rows: &[(String, u32)]) -> Vec<u32> {
    rows.iter().map(|(_, u)| *u).collect()
}

#[tokio::test(start_paused = true)]
async fn load_more_storage_errors_become_sync_failed() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.ev.wait_for("restore", is_restore).await;
    h.env.repo.fail_next(PortError::Storage("io".into()));
    h.apply(Effect::LoadMore {
        view: View::mailbox(acc(), "INBOX"),
        before: None,
    });
    h.ev.wait_for(
        "failed",
        |a| matches!(a, Action::SyncFailed { error, .. } if error.contains("io")),
    )
    .await;
    // Unified with no account: nobody to report to, nothing emitted.
    h.env.repo.fail_next(PortError::Storage("io".into()));
    h.apply(Effect::LoadMore {
        view: View::Unified,
        before: None,
    });
    h.ev.settle(ms(100)).await;
    assert_eq!(h.ev.seen.len(), 2);
    // With an account, one SyncFailed.
    h.env.connector.probe().set_offline(true);
    h.sync.add_account(wiring(&h.env));
    h.ev.settle(ms(10)).await;
    h.env.repo.fail_always(PortError::Storage("io".into()));
    h.apply(Effect::LoadMore {
        view: View::Unified,
        before: None,
    });
    h.ev.wait_for(
        "failed",
        |a| matches!(a, Action::SyncFailed { account, .. } if *account == acc()),
    )
    .await;
    h.env.repo.clear_failures();
    h.shutdown().await;
}

#[test]
fn older_page_handles_long_runs_of_equal_dates() {
    // 300 rows with the same date, then 10 older ones.
    let rows: Vec<MessageSummary> = (0..310u32)
        .map(|i| summary("a", "INBOX", 1000 - i, if i < 300 { 500 } else { 100 }))
        .collect();
    let fetch = |limit: u32, offset: u32| {
        Ok(rows
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .cloned()
            .collect())
    };
    let (page, end) = older_page(fetch, Some(Timestamp::from_secs(500))).unwrap();
    assert_eq!(page.len(), 310);
    assert!(end);
    let (page, end) = older_page(fetch, Some(Timestamp::from_secs(600))).unwrap();
    assert_eq!(page.len(), PAGE as usize);
    assert!(!end);
    let err = older_page(
        |_, _| Err(PortError::Storage("x".into())),
        Some(Timestamp::from_secs(1)),
    );
    assert!(err.is_err());
    assert!(older_page(|_, _| Err(PortError::Storage("x".into())), None).is_err());
}

// ------------------------------------------------------- misc. routing ----

#[tokio::test(start_paused = true)]
async fn ui_effects_are_returned_as_err() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    let d = deps(&h.env);
    let w = wiring(&h.env);
    assert!(format!("{d:?} {w:?}").contains("RuntimeDeps"));
    // Should a UI effect reach the dispatcher anyway, it is ignored.
    h.sync
        .tx
        .try_send(Msg::Effect(Effect::Notify("x".into())))
        .unwrap();
    for e in [
        Effect::Notify("New mail".into()),
        Effect::PersistSettings(FeatureFlags::default()),
        Effect::ShowError("boom".into()),
    ] {
        assert_eq!(h.sync.apply(e.clone()), Err(e));
    }
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn unknown_accounts_get_failure_answers() {
    let env = TestEnv::new();
    let stray = op(3, OpKind::Delete, 1, env.clock.now());
    let mut h = Harness::start(env);
    h.ev.wait_for("restore", is_restore).await;
    let ghost = AccountId::new("ghost");
    h.apply(Effect::Sync(ghost.clone()));
    h.ev
        .wait_for("sync failed", |a| matches!(a, Action::SyncFailed { account, error } if *account == ghost && error.contains("unknown account")))
        .await;
    h.apply(Effect::FetchBody(inbox_id(1)));
    h.ev.wait_for("body failed", |a| matches!(a, Action::BodyFailed(..)))
        .await;
    h.apply(Effect::EnqueueOp(stray.clone()));
    h.ev.wait_for("op failed", |a| {
        matches!(
            a,
            Action::OpFailed {
                op: OpId(3),
                retryable: false,
                ..
            }
        )
    })
    .await;
    h.apply(Effect::EnqueueOp(PendingOp {
        targets: vec![],
        id: OpId(4),
        ..stray.clone()
    }));
    h.ev
        .wait_for("no targets", |a| matches!(a, Action::OpFailed { op: OpId(4), retryable: false, error } if error.contains("no targets")))
        .await;
    h.apply(Effect::ExecuteOp(OpId(9)));
    h.ev.wait_for("unknown op", |a| {
        matches!(
            a,
            Action::OpFailed {
                op: OpId(9),
                retryable: false,
                ..
            }
        )
    })
    .await;
    // CancelOp of an op nobody runs: removed from the repository, no event.
    h.env.repo.save_op(&stray).unwrap();
    let n = h.ev.seen.len();
    h.apply(Effect::CancelOp(OpId(3)));
    h.ev.settle(ms(100)).await;
    assert!(h.env.repo.pending_ops().unwrap().is_empty());
    h.env.repo.fail_next(PortError::Storage("x".into()));
    h.apply(Effect::CancelOp(OpId(3)));
    h.ev.settle(ms(100)).await;
    assert_eq!(h.ev.seen.len(), n);
    h.apply(Effect::Send {
        id: SendId(5),
        draft: draft("acc@example.com"),
    });
    h.ev.wait_for("send failed", |a| {
        matches!(a, Action::SendFailed { id: SendId(5), .. })
    })
    .await;
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn orphaned_restored_op_cancelled_before_its_account_is_added() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    env.repo
        .save_op(&op(2, OpKind::Delete, 1, env.clock.now()))
        .unwrap();
    let mut h = Harness::start(env);
    h.ev.wait_for("restore", is_restore).await;
    h.apply(Effect::CancelOp(OpId(2)));
    h.ev.settle(ms(100)).await;
    h.online().await;
    h.ev.settle(Duration::from_secs(20)).await;
    assert!(cmds(&h.env, "MOVE").is_empty());
    assert!(h.env.repo.pending_ops().unwrap().is_empty());
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn set_metered_pauses_the_index_and_resumes() {
    let env = TestEnv::new();
    fill_inbox(&env, 3);
    let mut h = Harness::start(env);
    h.sync.set_metered(true);
    h.online().await;
    h.ev.settle(Duration::from_secs(30)).await;
    assert!(
        cmds(&h.env, "UID FETCH INBOX")
            .iter()
            .all(|c| !c.ends_with("TEXT"))
    );
    assert_eq!(h.ev.count(|a| matches!(a, Action::IndexProgress { .. })), 0);
    h.sync.set_metered(false);
    h.ev.wait_for(
        "indexed",
        |a| matches!(a, Action::IndexProgress { done, total, .. } if done == total && *total > 0),
    )
    .await;
    assert_eq!(
        h.env
            .imap
            .commands()
            .iter()
            .filter(|c| c.ends_with("TEXT"))
            .count(),
        1,
        "one batched text fetch for the three messages"
    );
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn remove_account_stops_its_actor_and_idle() {
    let env = TestEnv::new();
    fill_inbox(&env, 1);
    let mut h = Harness::start(env);
    h.online().await;
    let now = h.env.clock.now();
    h.apply(Effect::EnqueueOp(op(1, OpKind::Delete, 1, now)));
    h.sync.remove_account(&acc());
    h.ev.settle(ms(100)).await;
    let idles = h.env.connector.idle_probe().calls().len();
    let connects = h.env.connector.probe().calls().len();
    h.ev.settle(mins(60)).await;
    assert_eq!(h.env.connector.idle_probe().calls().len(), idles);
    assert_eq!(h.env.connector.probe().calls().len(), connects);
    assert!(cmds(&h.env, "MOVE").is_empty());
    h.apply(Effect::Sync(acc()));
    h.ev.wait_for(
        "unknown",
        |a| matches!(a, Action::SyncFailed { error, .. } if error.contains("unknown")),
    )
    .await;
    h.apply(Effect::ExecuteOp(OpId(1)));
    h.ev
        .wait_for("owner gone", |a| matches!(a, Action::OpFailed { op: OpId(1), retryable: false, error } if error.contains("unknown account")))
        .await;
    // Removing twice, or an unknown id, is harmless; re-adding works.
    h.sync.remove_account(&acc());
    h.sync.remove_account(&AccountId::new("nope"));
    h.sync.add_account(wiring(&h.env));
    h.ev.wait_for("online again", |a| is_conn(a, Connectivity::Online))
        .await;
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn adding_an_account_twice_replaces_its_actor() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.online().await;
    h.sync.add_account(wiring(&h.env));
    h.ev.settle(ms(500)).await;
    let connects = h.env.connector.probe().calls();
    assert_eq!(connects.iter().filter(|c| *c == "CONNECT").count(), 2);
    h.ev.settle(mins(30)).await;
    // Each actor waited once at its start; only the new one re-issued IDLE since.
    assert_eq!(h.env.connector.idle_probe().calls().len(), 3);
    h.ev.settle(mins(25)).await;
    assert_eq!(h.env.connector.idle_probe().calls().len(), 4);
    h.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn shutdown_stops_every_task() {
    let env = TestEnv::new();
    fill_inbox(&env, 2);
    let mut h = Harness::start(env);
    h.online().await;
    h.sync.remove_account(&acc());
    h.sync.add_account(wiring(&h.env));
    h.apply(Effect::RunSearch {
        query: parse_query("word1"),
        text: "word1".into(),
    });
    h.shutdown().await;
    sleep(ms(10)).await;
    h.ev.drain();
    assert!(h.ev.is_closed(), "every event sender is gone");
    // The handle outlives the runtime and drops requests silently.
    h.apply(Effect::Sync(acc()));
    h.sync.add_account(wiring(&h.env));
    h.sync.set_metered(true);
    let idles = h.env.connector.idle_probe().calls().len();
    sleep(mins(60)).await;
    assert_eq!(h.env.connector.idle_probe().calls().len(), idles);
    let _ = raw(1);
}

#[tokio::test(start_paused = true)]
async fn dropping_every_handle_stops_the_dispatcher() {
    let env = TestEnv::new();
    let (rt, rx) = SyncRuntime::start(deps(&env));
    let mut ev = Events::new(rx);
    rt.handle().add_account(wiring(&env));
    ev.wait_for("online", |a| is_conn(a, Connectivity::Online))
        .await;
    let SyncRuntime { handle, task } = rt;
    drop(handle);
    crate::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("dispatcher stopped")
        .unwrap();
}

/// A connector whose `connect` never finishes (an unresponsive server).
#[derive(Debug)]
struct Hanging;

#[async_trait::async_trait]
impl ImapConnector for Hanging {
    async fn connect(&self) -> tailbox_core::PortResult<Arc<dyn tailbox_core::ImapPort>> {
        std::future::pending().await
    }
    async fn connect_idle(
        &self,
        _: &str,
    ) -> tailbox_core::PortResult<Box<dyn crate::connect::IdleSession>> {
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_aborts_an_actor_stuck_in_connect() {
    let env = TestEnv::new();
    let mut h = Harness::start(env);
    h.sync.add_account(AccountWiring {
        imap: Arc::new(Hanging),
        ..wiring(&h.env)
    });
    h.ev.settle(ms(10)).await;
    let start = h.env.clock.now();
    h.shutdown().await;
    let waited = h.env.clock.now().as_millis() - start.as_millis();
    assert_eq!(waited, i64::try_from(SHUTDOWN_GRACE.as_millis()).unwrap());
    h.ev.drain();
    assert!(h.ev.is_closed());
}
