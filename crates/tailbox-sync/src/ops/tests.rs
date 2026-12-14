//! Tests of the op executor against the fakes, in paused tokio time.

use super::*;
use crate::testing::TestEnv;
use crate::time::sleep;
use async_trait::async_trait;
use std::time::Duration;
use tailbox_core::Clock;
use tailbox_core::testing::FakeImap;
use tailbox_core::{
    Flags, MailRepository, Mailbox, MailboxRole, MailboxStatus, MessageSummary, OpKind, PortError,
    RemoteHeader, RemoteMailbox, UNDO_WINDOW_MS,
};

const ROLES: [(&str, MailboxRole); 6] = [
    ("INBOX", MailboxRole::Inbox),
    ("Sent", MailboxRole::Sent),
    ("Drafts", MailboxRole::Drafts),
    ("Trash", MailboxRole::Trash),
    ("Junk", MailboxRole::Junk),
    ("Archive", MailboxRole::Archive),
];

/// Store the six folders of the fake server in the repository (UIDVALIDITY 1, like the fake).
fn seed_mailboxes(env: &TestEnv, skip: &[MailboxRole]) {
    let boxes: Vec<Mailbox> = ROLES
        .iter()
        .filter(|(_, r)| !skip.contains(r))
        .map(|(p, r)| Mailbox {
            uidvalidity: 1,
            ..Mailbox::new(env.account.id.clone(), *p, *r)
        })
        .collect();
    env.repo.upsert_mailboxes(&boxes).unwrap();
}

/// A message on the server and in the cache.
fn add_msg(env: &TestEnv, path: &str, flags: Flags) -> MessageId {
    let uid = env
        .imap
        .add_message(path, b"Subject: hi\r\n\r\nbody", flags);
    let id = MessageId::new(env.account.id.clone(), path, 1, uid);
    env.repo
        .upsert_messages(&[MessageSummary {
            id: id.clone(),
            from: None,
            to: vec![],
            subject: "hi".into(),
            date: Timestamp::from_secs(1),
            flags,
            preview: String::new(),
            has_attachments: false,
            size: 1,
            thread_key: String::new(),
        }])
        .unwrap();
    id
}

fn caps() -> Capabilities {
    Capabilities {
        condstore: true,
        move_ext: true,
        uidplus: true,
        special_use: true,
        idle: true,
        ..Capabilities::default()
    }
}

fn gmail_caps(env: &TestEnv) -> Capabilities {
    let c = Capabilities {
        gmail: true,
        ..caps()
    };
    env.imap.set_capabilities(c);
    c
}

fn op(env: &TestEnv, id: u64, kind: OpKind, targets: Vec<MessageId>) -> PendingOp {
    PendingOp {
        id: OpId(id),
        kind,
        targets,
        not_before: env.clock.now().plus_millis(UNDO_WINDOW_MS),
        attempts: 0,
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn ready_env() -> TestEnv {
    let env = TestEnv::new();
    seed_mailboxes(&env, &[]);
    env
}

/// Enqueue, release after the undo window and run once; returns the summary.
async fn run_one(
    env: &TestEnv,
    kind: OpKind,
    targets: Vec<MessageId>,
    c: Capabilities,
) -> RunSummary {
    let mut ex = OpExecutor::new(env.ctx());
    ex.enqueue(op(env, 1, kind, targets)).await.unwrap();
    sleep(ms(5_000)).await;
    ex.release(OpId(1));
    let s = ex.run_due(&env.imap, &c).await;
    assert_eq!(ex.pending(), s.retrying);
    s
}

fn succeeded(env: &TestEnv, id: u64) {
    assert_eq!(env.drain_events(), vec![Action::OpSucceeded(OpId(id))]);
    assert_eq!(env.repo.pending_ops().unwrap(), vec![]);
}

fn ok() -> RunSummary {
    RunSummary {
        succeeded: 1,
        ..RunSummary::default()
    }
}

fn failed_for_good(env: &TestEnv, id: u64, needle: &str) {
    let ev = env.drain_events();
    assert_eq!(ev.len(), 1, "{ev:?}");
    let Action::OpFailed {
        op,
        retryable,
        error,
    } = &ev[0]
    else {
        panic!("expected OpFailed, got {ev:?}");
    };
    assert_eq!(*op, OpId(id));
    assert!(!retryable);
    assert!(error.contains(needle), "{error:?} lacks {needle:?}");
    assert_eq!(env.repo.pending_ops().unwrap(), vec![]);
}

// ---- undo window ----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn undo_within_5s_sends_zero_imap_commands() {
    let env = ready_env();
    let m = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    let o = op(&env, 1, OpKind::Delete, vec![m.clone()]);
    let not_before = o.not_before;
    ex.enqueue(o).await.unwrap();
    assert_eq!(env.repo.pending_ops().unwrap().len(), 1);
    // Runs before the window ends do nothing.
    assert_eq!(ex.run_due(&env.imap, &caps()).await, RunSummary::default());
    sleep(ms(3_000)).await;
    ex.cancel(OpId(1)).await.unwrap();
    assert_eq!(ex.pending(), 0);
    assert_eq!(ex.next_wakeup(), None);
    // At and long after not_before (past the safety net) nothing is sent.
    sleep(ms(2_000)).await;
    assert!(env.clock.now() >= not_before);
    ex.run_due(&env.imap, &caps()).await;
    sleep(ms(60_000)).await;
    ex.release(OpId(1));
    assert_eq!(ex.run_due(&env.imap, &caps()).await, RunSummary::default());
    assert_eq!(env.imap.commands(), Vec::<String>::new());
    assert_eq!(env.repo.pending_ops().unwrap(), vec![]);
    assert_eq!(env.imap.uids("INBOX"), vec![m.uid]);
    assert_eq!(env.drain_events(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn cancel_of_unknown_id_is_a_noop() {
    let env = ready_env();
    let mut ex = OpExecutor::new(env.ctx());
    ex.cancel(OpId(42)).await.unwrap();
    assert_eq!(env.drain_events(), vec![]);
    assert_eq!(env.imap.commands(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn release_before_not_before_waits_for_it() {
    let env = ready_env();
    let m = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    let o = op(&env, 1, OpKind::Delete, vec![m]);
    let not_before = o.not_before;
    ex.enqueue(o).await.unwrap();
    sleep(ms(1_000)).await;
    ex.release(OpId(1));
    assert_eq!(ex.next_wakeup(), Some(not_before));
    assert_eq!(ex.run_due(&env.imap, &caps()).await, RunSummary::default());
    assert_eq!(env.imap.commands(), Vec::<String>::new());
    sleep(ms(4_000)).await;
    assert_eq!(ex.run_due(&env.imap, &caps()).await, ok());
    assert_eq!(env.imap.commands(), ["MOVE INBOX 1 -> Trash"]);
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn release_after_not_before_runs_at_once() {
    let env = ready_env();
    let m = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    ex.enqueue(op(&env, 1, OpKind::Delete, vec![m]))
        .await
        .unwrap();
    sleep(ms(7_000)).await;
    // Past not_before but not yet released and before the safety net: nothing.
    assert_eq!(ex.run_due(&env.imap, &caps()).await, RunSummary::default());
    ex.release(OpId(1));
    assert_eq!(ex.next_wakeup(), Some(env.clock.now()));
    assert_eq!(ex.run_due(&env.imap, &caps()).await, ok());
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn safety_net_runs_an_op_that_is_never_released() {
    let env = ready_env();
    let m = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    let o = op(&env, 1, OpKind::Delete, vec![m]);
    let net = o.not_before.plus_millis(10_000);
    ex.enqueue(o).await.unwrap();
    assert_eq!(ex.next_wakeup(), Some(net));
    sleep(ms(14_999)).await;
    assert_eq!(ex.run_due(&env.imap, &caps()).await, RunSummary::default());
    sleep(ms(1)).await;
    assert_eq!(ex.run_due(&env.imap, &caps()).await, ok());
    assert_eq!(env.imap.commands(), ["MOVE INBOX 1 -> Trash"]);
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn enqueue_holds_the_op_even_when_persisting_fails() {
    let env = ready_env();
    let m = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    env.repo.fail_next(PortError::Storage("disk full".into()));
    assert!(
        ex.enqueue(op(&env, 1, OpKind::Delete, vec![m]))
            .await
            .is_err()
    );
    assert_eq!(ex.pending(), 1);
}

// ---- command sequences ----------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn delete_moves_to_trash_and_removes_cached_rows() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let b = add_msg(&env, "INBOX", Flags::EMPTY);
    let c = add_msg(&env, "Junk", Flags::EMPTY);
    let s = run_one(
        &env,
        OpKind::Delete,
        vec![b.clone(), c.clone(), a.clone()],
        caps(),
    )
    .await;
    assert_eq!(s, ok());
    assert_eq!(
        env.imap.commands(),
        ["MOVE INBOX 1,2 -> Trash", "MOVE Junk 1 -> Trash"]
    );
    assert_eq!(env.repo.get_messages(&[a, b, c]).unwrap(), vec![]);
    assert_eq!(env.imap.uids("Trash").len(), 3);
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn delete_without_move_capability_uses_the_fallback() {
    let env = ready_env();
    env.imap.set_capabilities(Capabilities {
        move_ext: false,
        ..caps()
    });
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let c = Capabilities {
        move_ext: false,
        ..caps()
    };
    assert_eq!(run_one(&env, OpKind::Delete, vec![a], c).await, ok());
    assert_eq!(env.imap.commands(), ["COPY+EXPUNGE INBOX 1 -> Trash"]);
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn delete_in_trash_expunges() {
    let env = ready_env();
    let a = add_msg(&env, "Trash", Flags::EMPTY);
    assert_eq!(
        run_one(&env, OpKind::Delete, vec![a.clone()], caps()).await,
        ok()
    );
    assert_eq!(env.imap.commands(), ["UID EXPUNGE Trash 1"]);
    assert_eq!(env.imap.uids("Trash"), Vec::<u32>::new());
    assert_eq!(env.repo.get_messages(&[a]).unwrap(), vec![]);
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn archive_moves_to_the_archive_folder() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let b = add_msg(&env, "Archive", Flags::EMPTY);
    assert_eq!(
        run_one(&env, OpKind::Archive, vec![a, b], caps()).await,
        ok()
    );
    // Messages already in Archive need no command.
    assert_eq!(env.imap.commands(), ["MOVE INBOX 1 -> Archive"]);
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn archive_on_gmail_inbox_removes_the_inbox_label() {
    let env = ready_env();
    let c = gmail_caps(&env);
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    assert_eq!(run_one(&env, OpKind::Archive, vec![a], c).await, ok());
    assert_eq!(
        env.imap.commands(),
        ["STORE INBOX 1 -X-GM-LABELS (\\Inbox)"]
    );
    assert_eq!(env.imap.uids("INBOX"), Vec::<u32>::new());
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn archive_on_gmail_elsewhere_moves_to_all_mail() {
    let mut env = TestEnv::new();
    env.imap.add_mailbox("[Gmail]/All Mail", None);
    env.account.special_folders = vec![(MailboxRole::Archive, "[Gmail]/All Mail".into())];
    seed_mailboxes(&env, &[MailboxRole::Archive]);
    let c = gmail_caps(&env);
    let a = add_msg(&env, "Junk", Flags::EMPTY);
    assert_eq!(run_one(&env, OpKind::Archive, vec![a], c).await, ok());
    assert_eq!(env.imap.commands(), ["MOVE Junk 1 -> [Gmail]/All Mail"]);
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn spam_flags_and_moves_to_junk() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    assert_eq!(run_one(&env, OpKind::Spam, vec![a], caps()).await, ok());
    assert_eq!(
        env.imap.commands(),
        ["STORE INBOX 1 +$Junk -$NotJunk", "MOVE INBOX 1 -> Junk"]
    );
    assert_eq!(env.imap.flags_of("Junk", 1), Some(Flags::JUNK));
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn not_spam_flags_and_moves_to_inbox() {
    let env = ready_env();
    let a = add_msg(&env, "Junk", Flags::JUNK);
    let b = add_msg(&env, "INBOX", Flags::JUNK);
    assert_eq!(
        run_one(&env, OpKind::NotSpam, vec![a, b], caps()).await,
        ok()
    );
    assert_eq!(
        env.imap.commands(),
        [
            "STORE INBOX 1 +$NotJunk -$Junk",
            "STORE Junk 1 +$NotJunk -$Junk",
            "MOVE Junk 1 -> INBOX"
        ]
    );
    succeeded(&env, 1);
}

#[tokio::test(start_paused = true)]
async fn not_spam_falls_back_to_literal_inbox() {
    let env = TestEnv::new();
    seed_mailboxes(&env, &[MailboxRole::Inbox]);
    let a = add_msg(&env, "Junk", Flags::JUNK);
    assert_eq!(run_one(&env, OpKind::NotSpam, vec![a], caps()).await, ok());
    assert_eq!(env.imap.commands().last().unwrap(), "MOVE Junk 1 -> INBOX");
}

#[tokio::test(start_paused = true)]
async fn flag_ops_store_flags_and_update_the_cache() {
    let cases = [
        (OpKind::MarkRead(true), Flags::EMPTY, "+\\Seen", Flags::SEEN),
        (
            OpKind::MarkRead(false),
            Flags::SEEN,
            "-\\Seen",
            Flags::EMPTY,
        ),
        (
            OpKind::Star(true),
            Flags::EMPTY,
            "+\\Flagged",
            Flags::FLAGGED,
        ),
        (
            OpKind::Star(false),
            Flags::FLAGGED,
            "-\\Flagged",
            Flags::EMPTY,
        ),
    ];
    for (kind, before, delta, after) in cases {
        let env = ready_env();
        let a = add_msg(&env, "INBOX", before);
        assert_eq!(
            run_one(&env, kind.clone(), vec![a.clone()], caps()).await,
            ok()
        );
        assert_eq!(
            env.imap.commands(),
            [format!("STORE INBOX 1 {delta}")],
            "{kind:?}"
        );
        assert_eq!(
            env.repo.get_messages(&[a]).unwrap()[0].flags,
            after,
            "{kind:?}"
        );
        assert_eq!(env.imap.flags_of("INBOX", 1), Some(after));
        succeeded(&env, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn execute_op_is_usable_on_its_own() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let o = op(&env, 1, OpKind::Star(true), vec![a]);
    execute_op(&env.ctx(), &env.imap, &caps(), &o)
        .await
        .unwrap();
    assert_eq!(env.imap.commands(), ["STORE INBOX 1 +\\Flagged"]);
}

// ---- permanent failures ---------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn stale_uidvalidity_is_a_permanent_failure_for_those_targets() {
    let env = ready_env();
    let fresh = add_msg(&env, "Junk", Flags::EMPTY);
    let stale = MessageId::new(env.account.id.clone(), "INBOX", 7, 1);
    let s = run_one(&env, OpKind::Delete, vec![stale, fresh.clone()], caps()).await;
    assert_eq!(
        s,
        RunSummary {
            failed: 1,
            ..RunSummary::default()
        }
    );
    // The valid group still ran; the stale ones never reached the server.
    assert_eq!(env.imap.commands(), ["MOVE Junk 1 -> Trash"]);
    assert_eq!(env.repo.get_messages(&[fresh]).unwrap(), vec![]);
    failed_for_good(&env, 1, "UIDVALIDITY of INBOX changed");
}

#[tokio::test(start_paused = true)]
async fn unknown_source_mailbox_is_permanent() {
    let env = ready_env();
    let unknown = MessageId::new(env.account.id.clone(), "Gone", 1, 1);
    run_one(&env, OpKind::Delete, vec![unknown], caps()).await;
    assert_eq!(env.imap.commands(), Vec::<String>::new());
    failed_for_good(&env, 1, "unknown mailbox Gone");
}

#[tokio::test(start_paused = true)]
async fn unknown_stored_uidvalidity_is_not_checked() {
    let env = TestEnv::new();
    env.repo
        .upsert_mailboxes(&[
            Mailbox::new(env.account.id.clone(), "INBOX", MailboxRole::Inbox),
            Mailbox::new(env.account.id.clone(), "Trash", MailboxRole::Trash),
        ])
        .unwrap();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    assert_eq!(run_one(&env, OpKind::Delete, vec![a], caps()).await, ok());
}

#[tokio::test(start_paused = true)]
async fn missing_special_folders_are_permanent_failures() {
    for (kind, role, text) in [
        (OpKind::Delete, MailboxRole::Trash, "no Trash folder"),
        (OpKind::Archive, MailboxRole::Archive, "no Archive folder"),
        (OpKind::Spam, MailboxRole::Junk, "no Junk folder"),
    ] {
        let env = TestEnv::new();
        seed_mailboxes(&env, &[role]);
        let a = add_msg(&env, "INBOX", Flags::EMPTY);
        let s = run_one(&env, kind, vec![a.clone()], caps()).await;
        assert_eq!(s.failed, 1);
        assert_eq!(env.imap.commands(), Vec::<String>::new());
        assert_eq!(env.repo.get_messages(&[a]).unwrap().len(), 1);
        failed_for_good(&env, 1, text);
    }
}

#[tokio::test(start_paused = true)]
async fn permanent_server_error_emits_op_failed_and_removes_the_op() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    env.imap
        .fail_next(PortError::Permanent("NO [CANNOT] nope".into()));
    let s = run_one(&env, OpKind::Delete, vec![a.clone()], caps()).await;
    assert_eq!(s.failed, 1);
    failed_for_good(&env, 1, "nope");
    assert_eq!(env.repo.get_messages(&[a]).unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn repository_error_while_resolving_folders_is_permanent() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    ex.restore(vec![op(&env, 1, OpKind::Delete, vec![a])]);
    sleep(ms(5_000)).await;
    env.repo.fail_next(PortError::Storage("locked".into()));
    assert_eq!(ex.run_due(&env.imap, &caps()).await.failed, 1);
    failed_for_good(&env, 1, "locked");
}

// ---- retries --------------------------------------------------------------------------------

fn retry_event(env: &TestEnv) -> bool {
    match env.drain_events().as_slice() {
        [Action::OpFailed { retryable, .. }] => *retryable,
        other => panic!("expected one OpFailed, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn offline_retries_with_growing_backoff_then_succeeds() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    ex.enqueue(op(&env, 1, OpKind::Delete, vec![a]))
        .await
        .unwrap();
    sleep(ms(5_000)).await;
    ex.release(OpId(1));
    env.imap.set_offline(true);
    let mut last = 0;
    for attempt in 1..=6u32 {
        let s = ex.run_due(&env.imap, &caps()).await;
        assert_eq!(s.retrying, 1, "attempt {attempt}");
        assert!(retry_event(&env));
        assert_eq!(env.repo.pending_ops().unwrap()[0].attempts, attempt);
        let wait = ex.next_wakeup().unwrap().as_millis() - env.clock.now().as_millis();
        assert!(wait >= last, "backoff shrank: {wait} < {last}");
        assert!(wait <= 2_000 << (attempt - 1));
        last = wait;
        // Nothing happens before the retry time.
        sleep(ms(wait.unsigned_abs() - 1)).await;
        assert_eq!(ex.run_due(&env.imap, &caps()).await, RunSummary::default());
        sleep(ms(1)).await;
    }
    assert!(last >= 32_000, "6th delay {last} should be at least 32 s");
    env.imap.set_offline(false);
    assert_eq!(ex.run_due(&env.imap, &caps()).await, ok());
    assert_eq!(env.imap.commands(), ["MOVE INBOX 1 -> Trash"]);
    succeeded(&env, 1);
    assert_eq!(ex.next_wakeup(), None);
}

#[tokio::test(start_paused = true)]
async fn offline_retries_are_unlimited() {
    let mut env = ready_env();
    env.settings.max_transient_attempts = 2;
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    ex.restore(vec![op(&env, 1, OpKind::Delete, vec![a])]);
    env.imap.set_offline(true);
    for _ in 0..10 {
        sleep(ms(400_000)).await;
        assert_eq!(ex.run_due(&env.imap, &caps()).await.retrying, 1);
    }
    assert_eq!(ex.pending(), 1);
}

#[tokio::test(start_paused = true)]
async fn transient_failures_give_up_after_the_limit() {
    let mut env = ready_env();
    env.settings.max_transient_attempts = 3;
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    ex.restore(vec![op(&env, 1, OpKind::Delete, vec![a])]);
    env.imap
        .fail_always(PortError::Transient("try again".into()));
    sleep(ms(5_000)).await;
    for _ in 0..2 {
        assert_eq!(ex.run_due(&env.imap, &caps()).await.retrying, 1);
        assert!(retry_event(&env));
        sleep(ms(10_000)).await;
    }
    // Auth counts like a transient failure.
    env.imap.clear_failures();
    env.imap.fail_next(PortError::Auth("expired".into()));
    assert_eq!(ex.run_due(&env.imap, &caps()).await.failed, 1);
    failed_for_good(&env, 1, "expired");
    assert_eq!(ex.pending(), 0);
    assert_eq!(env.imap.commands(), Vec::<String>::new());
}

/// A server whose `MOVE` from `INBOX` fails with `Offline`; everything else is delegated.
#[derive(Debug, Clone)]
struct InboxMoveOffline(FakeImap);

#[async_trait]
impl ImapPort for InboxMoveOffline {
    async fn capabilities(&self) -> PortResult<Capabilities> {
        self.0.capabilities().await
    }
    async fn list_mailboxes(&self) -> PortResult<Vec<RemoteMailbox>> {
        self.0.list_mailboxes().await
    }
    async fn select(&self, path: &str) -> PortResult<MailboxStatus> {
        self.0.select(path).await
    }
    async fn list_uids(&self, path: &str) -> PortResult<Vec<u32>> {
        self.0.list_uids(path).await
    }
    async fn fetch_headers(&self, path: &str, uids: &[u32]) -> PortResult<Vec<RemoteHeader>> {
        self.0.fetch_headers(path, uids).await
    }
    async fn fetch_flags_since(&self, path: &str, modseq: u64) -> PortResult<Vec<(u32, Flags)>> {
        self.0.fetch_flags_since(path, modseq).await
    }
    async fn fetch_raw(&self, path: &str, uid: u32) -> PortResult<Vec<u8>> {
        self.0.fetch_raw(path, uid).await
    }
    async fn fetch_text_parts(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Vec<u8>)>> {
        self.0.fetch_text_parts(path, uids).await
    }
    async fn store_flags(
        &self,
        path: &str,
        uids: &[u32],
        add: Flags,
        remove: Flags,
    ) -> PortResult<()> {
        self.0.store_flags(path, uids, add, remove).await
    }
    async fn move_messages(&self, path: &str, uids: &[u32], dest: &str) -> PortResult<()> {
        if path == "INBOX" {
            return Err(PortError::Offline("link down".into()));
        }
        self.0.move_messages(path, uids, dest).await
    }
    async fn expunge(&self, path: &str, uids: &[u32]) -> PortResult<()> {
        self.0.expunge(path, uids).await
    }
    async fn append(&self, path: &str, flags: Flags, raw: &[u8]) -> PortResult<Option<u32>> {
        self.0.append(path, flags, raw).await
    }
}

#[tokio::test(start_paused = true)]
async fn partial_success_retries_only_the_remaining_targets() {
    let env = ready_env();
    let done = add_msg(&env, "Archive", Flags::EMPTY);
    let rest = add_msg(&env, "INBOX", Flags::EMPTY);
    let mut ex = OpExecutor::new(env.ctx());
    ex.restore(vec![op(
        &env,
        1,
        OpKind::Delete,
        vec![rest.clone(), done.clone()],
    )]);
    sleep(ms(5_000)).await;
    let flaky = InboxMoveOffline(env.imap.clone());
    // Exercise the delegating methods once so the wrapper stays honest.
    assert!(flaky.capabilities().await.unwrap().move_ext);
    assert_eq!(flaky.list_mailboxes().await.unwrap().len(), 6);
    assert_eq!(flaky.select("Archive").await.unwrap().uidvalidity, 1);
    assert_eq!(flaky.list_uids("Archive").await.unwrap(), vec![1]);
    assert_eq!(flaky.fetch_headers("Archive", &[1]).await.unwrap().len(), 1);
    assert!(flaky.fetch_flags_since("Archive", 0).await.is_ok());
    assert!(flaky.fetch_raw("Archive", 1).await.is_ok());
    assert!(flaky.fetch_text_parts("Archive", &[1]).await.is_ok());
    assert!(flaky.expunge("Drafts", &[]).await.is_ok());
    assert!(flaky.append("Drafts", Flags::EMPTY, b"x").await.is_ok());
    env.imap.clear_commands();

    assert_eq!(ex.run_due(&flaky, &caps()).await.retrying, 1);
    assert!(retry_event(&env));
    assert_eq!(env.imap.commands(), ["MOVE Archive 1 -> Trash"]);
    assert_eq!(env.repo.get_messages(&[done]).unwrap(), vec![]);
    let persisted = env.repo.pending_ops().unwrap();
    assert_eq!(persisted[0].targets, vec![rest.clone()]);
    assert_eq!(persisted[0].attempts, 1);

    sleep(ms(5_000)).await;
    env.imap.clear_commands();
    assert_eq!(ex.run_due(&env.imap, &caps()).await, ok());
    assert_eq!(env.imap.commands(), ["MOVE INBOX 1 -> Trash"]);
    succeeded(&env, 1);
}

// ---- restore --------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn restored_ops_run_at_not_before_without_release() {
    let env = ready_env();
    let a = add_msg(&env, "INBOX", Flags::EMPTY);
    let b = add_msg(&env, "INBOX", Flags::EMPTY);
    // Persisted by a "previous run".
    let first = op(&env, 1, OpKind::Delete, vec![a]);
    let mut second = op(&env, 2, OpKind::MarkRead(true), vec![b]);
    second.not_before = env.clock.now().plus_millis(-60_000);
    env.repo.save_op(&first).unwrap();
    env.repo.save_op(&second).unwrap();
    let other = PendingOp {
        targets: vec![MessageId::new(
            tailbox_core::AccountId::new("other"),
            "INBOX",
            1,
            1,
        )],
        ..op(&env, 3, OpKind::Delete, vec![])
    };

    let mut ex = OpExecutor::new(env.ctx());
    let mut persisted = env.repo.pending_ops().unwrap();
    persisted.push(other);
    ex.restore(persisted);
    assert_eq!(ex.pending(), 2, "ops of other accounts are skipped");
    assert_eq!(ex.next_wakeup(), Some(second.not_before));
    assert_eq!(ex.run_due(&env.imap, &caps()).await, ok());
    assert_eq!(env.imap.commands(), ["STORE INBOX 2 +\\Seen"]);
    assert_eq!(env.drain_events(), vec![Action::OpSucceeded(OpId(2))]);

    sleep(ms(5_000)).await;
    assert_eq!(ex.run_due(&env.imap, &caps()).await, ok());
    succeeded(&env, 1);
}
