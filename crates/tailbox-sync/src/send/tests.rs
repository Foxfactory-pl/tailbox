//! Tests of the outbox against the fakes, in paused tokio time.

use super::*;
use crate::outbox::MemoryOutbox;
use crate::testing::TestEnv;
use crate::time::sleep;
use std::time::Duration;
use tailbox_core::{AccountId, Address, Clock, MailRepository, Mailbox};

fn seed_sent(env: &TestEnv) {
    let boxes = [("INBOX", MailboxRole::Inbox), ("Sent", MailboxRole::Sent)]
        .map(|(p, r)| Mailbox::new(env.account.id.clone(), p, r));
    env.repo.upsert_mailboxes(&boxes).unwrap();
}

fn draft() -> Draft {
    Draft {
        from: Address::named("Acc", "acc@example.com"),
        to: vec![Address::new("bob@example.org")],
        cc: vec![Address::new("carol@example.org")],
        bcc: vec![Address::new("dave@example.org")],
        subject: "Hello".into(),
        body: "Hi Bob".into(),
        ..Draft::default()
    }
}

fn caps() -> Capabilities {
    Capabilities {
        move_ext: true,
        uidplus: true,
        special_use: true,
        ..Capabilities::default()
    }
}

struct Fixture {
    env: TestEnv,
    store: MemoryOutbox,
    outbox: Outbox,
}

fn fixture_with(env: TestEnv) -> Fixture {
    seed_sent(&env);
    let store = MemoryOutbox::default();
    let outbox = Outbox::new(env.ctx(), Arc::new(store.clone()));
    Fixture { env, store, outbox }
}

fn fixture() -> Fixture {
    fixture_with(TestEnv::new())
}

impl Fixture {
    async fn run(&mut self, c: Capabilities) -> RunSummary {
        let imap: &dyn ImapPort = &self.env.imap;
        self.outbox
            .run_due(&self.env.smtp, Some(imap), Some(&c))
            .await
    }
    fn stored(&self) -> Vec<OutboxItem> {
        self.store.load(&self.env.account.id).unwrap()
    }
}

fn ok() -> RunSummary {
    RunSummary {
        succeeded: 1,
        ..RunSummary::default()
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[tokio::test(start_paused = true)]
async fn send_success_appends_to_sent() {
    let mut f = fixture();
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(f.stored().len(), 1);
    assert_eq!(f.outbox.pending(), 1);
    assert_eq!(f.outbox.next_wakeup(), Some(f.env.clock.now()));
    assert_eq!(f.run(caps()).await, ok());

    let sent = f.env.smtp.sent();
    assert_eq!(sent.len(), 1);
    let (envelope, raw) = &sent[0];
    assert_eq!(envelope.from, "acc@example.com");
    assert_eq!(
        envelope.recipients,
        ["bob@example.org", "carol@example.org", "dave@example.org"]
    );
    let text = String::from_utf8_lossy(raw);
    assert!(text.contains("@example.com>"), "Message-ID domain: {text}");
    assert!(!text.contains("dave@"), "Bcc must not be in the headers");

    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
    assert_eq!(f.env.imap.commands(), ["APPEND Sent \\Seen"]);
    assert_eq!(f.env.imap.raw_of("Sent", 1).as_ref(), Some(raw));
    assert_eq!(f.stored(), vec![]);
    assert_eq!(f.outbox.pending(), 0);
    assert_eq!(f.outbox.next_wakeup(), None);
}

#[tokio::test(start_paused = true)]
async fn sent_folder_override_is_used() {
    let mut env = TestEnv::new();
    env.imap.add_mailbox("Sent Items", None);
    env.account.special_folders = vec![(MailboxRole::Sent, "Sent Items".into())];
    let mut f = fixture_with(env);
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(f.run(caps()).await, ok());
    assert_eq!(f.env.imap.commands(), ["APPEND Sent Items \\Seen"]);
}

#[tokio::test(start_paused = true)]
async fn gmail_skips_append() {
    let mut f = fixture();
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    let gmail = Capabilities {
        gmail: true,
        ..caps()
    };
    assert_eq!(f.run(gmail).await, ok());
    assert_eq!(f.env.smtp.sent().len(), 1);
    assert_eq!(f.env.imap.commands(), Vec::<String>::new());
    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
}

#[tokio::test(start_paused = true)]
async fn outlook_skips_append() {
    let mut env = TestEnv::new();
    env.account.imap.host = "outlook.office365.com".into();
    let mut f = fixture_with(env);
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(f.run(caps()).await, ok());
    assert_eq!(f.env.imap.commands(), Vec::<String>::new());
}

#[test]
fn needs_sent_copy_checks_hosts_by_label() {
    let mut a = crate::testing::test_account();
    for host in [
        "imap-mail.outlook.com",
        "OUTLOOK.COM.",
        "smtp.live.com",
        "hotmail.com",
    ] {
        a.imap.host = host.into();
        assert!(!needs_sent_copy(&a, &Capabilities::default()), "{host}");
    }
    a.imap.host = "notoutlook.com".into();
    assert!(needs_sent_copy(&a, &Capabilities::default()));
    assert_eq!(domain_of("x@y.z"), Some("y.z"));
    assert_eq!(domain_of("x@ "), None);
    assert_eq!(domain_of("nobody"), None);
}

#[tokio::test(start_paused = true)]
async fn append_failure_still_reports_send_finished() {
    let mut f = fixture();
    f.env
        .imap
        .fail_next(PortError::Permanent("NO [OVERQUOTA]".into()));
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(f.run(caps()).await, ok());
    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
    assert_eq!(f.env.imap.uids("Sent"), Vec::<u32>::new());
}

#[tokio::test(start_paused = true)]
async fn no_imap_session_or_sent_folder_skips_the_copy() {
    // Session down.
    let mut f = fixture();
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(f.outbox.run_due(&f.env.smtp, None, None).await, ok());
    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
    assert_eq!(f.env.imap.commands(), Vec::<String>::new());

    // No Sent folder known.
    let env = TestEnv::new();
    let store = MemoryOutbox::default();
    let mut outbox = Outbox::new(env.ctx(), Arc::new(store));
    outbox.submit(SendId(2), draft()).await.unwrap();
    let imap: &dyn ImapPort = &env.imap;
    assert_eq!(
        outbox.run_due(&env.smtp, Some(imap), Some(&caps())).await,
        ok()
    );
    assert_eq!(env.imap.commands(), Vec::<String>::new());

    // Folder lookup fails.
    let mut f = fixture();
    f.outbox.submit(SendId(3), draft()).await.unwrap();
    f.env.repo.fail_next(PortError::Storage("locked".into()));
    assert_eq!(f.run(caps()).await, ok());
    assert_eq!(f.env.imap.commands(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn offline_send_waits_in_the_outbox_and_is_replayed() {
    let mut f = fixture();
    f.env.smtp.set_offline(true);
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    let first_try = f.env.clock.now();
    let mut last = 0;
    for attempt in 1..=4u32 {
        let s = f.run(caps()).await;
        assert_eq!(
            s,
            RunSummary {
                retrying: 1,
                ..RunSummary::default()
            }
        );
        assert_eq!(
            f.env.drain_events(),
            vec![],
            "nothing is emitted while retrying"
        );
        assert_eq!(f.stored()[0].attempts, attempt);
        let wait = f.outbox.next_wakeup().unwrap().as_millis() - f.env.clock.now().as_millis();
        assert!(wait >= last && wait > 0);
        last = wait;
        sleep(ms(wait.unsigned_abs() - 1)).await;
        assert_eq!(f.run(caps()).await, RunSummary::default());
        sleep(ms(1)).await;
    }
    f.env.smtp.set_offline(false);
    assert_eq!(f.run(caps()).await, ok());
    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
    assert_eq!(f.stored(), vec![]);
    // Built once: the Date header is the time of the first attempt.
    let raw = String::from_utf8_lossy(&f.env.smtp.sent()[0].1).into_owned();
    let date = tailbox_mime::parse_message(raw.as_bytes()).unwrap().date;
    assert_eq!(date.map(Timestamp::as_secs), Some(first_try.as_secs()));
}

#[tokio::test(start_paused = true)]
async fn permanent_smtp_failure_reports_send_failed() {
    let mut f = fixture();
    f.env
        .smtp
        .fail_next(PortError::Permanent("550 mailbox unavailable".into()));
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(
        f.run(caps()).await,
        RunSummary {
            failed: 1,
            ..RunSummary::default()
        }
    );
    assert_eq!(
        f.env.drain_events(),
        vec![Action::SendFailed {
            id: SendId(1),
            error: "permanent failure: 550 mailbox unavailable".into()
        }]
    );
    assert_eq!(f.stored(), vec![]);
    assert_eq!(f.outbox.pending(), 0);
    assert_eq!(f.env.imap.commands(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn transient_smtp_failures_give_up_after_the_limit() {
    let mut env = TestEnv::new();
    env.settings.max_transient_attempts = 2;
    let mut f = fixture_with(env);
    f.env.smtp.fail_next(PortError::Transient("451".into()));
    f.env.smtp.fail_next(PortError::Auth("535".into()));
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(f.run(caps()).await.retrying, 1);
    sleep(ms(10_000)).await;
    assert_eq!(f.run(caps()).await.failed, 1);
    assert!(matches!(
        f.env.drain_events().as_slice(),
        [Action::SendFailed { id: SendId(1), error }] if error.contains("535")
    ));
    assert_eq!(f.env.smtp.sent(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn restore_loads_this_accounts_items() {
    let env = TestEnv::new();
    seed_sent(&env);
    let store = MemoryOutbox::default();
    for (id, account) in [(1, env.account.id.clone()), (2, AccountId::new("other"))] {
        store
            .save(&OutboxItem {
                id: SendId(id),
                account,
                draft: draft(),
                attempts: 3,
                sent_copy: None,
            })
            .unwrap();
    }
    let mut outbox = Outbox::new(env.ctx(), Arc::new(store.clone()));
    outbox.submit(SendId(5), draft()).await.unwrap();
    assert_eq!(outbox.restore().await.unwrap(), 1);
    assert_eq!(outbox.restore().await.unwrap(), 0, "already queued");
    assert_eq!(outbox.pending(), 2);
    let imap: &dyn ImapPort = &env.imap;
    let s = outbox.run_due(&env.smtp, Some(imap), Some(&caps())).await;
    assert_eq!(s.succeeded, 2);
    assert_eq!(
        env.drain_events(),
        vec![
            Action::SendFinished(SendId(1)),
            Action::SendFinished(SendId(5))
        ]
    );
    assert_eq!(store.load(&AccountId::new("other")).unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn restore_propagates_store_errors() {
    #[derive(Debug)]
    struct Broken;
    impl OutboxStore for Broken {
        fn save(&self, _: &OutboxItem) -> PortResult<()> {
            Err(PortError::Storage("ro".into()))
        }
        fn load(&self, _: &AccountId) -> PortResult<Vec<OutboxItem>> {
            Err(PortError::Storage("ro".into()))
        }
        fn remove(&self, _: SendId) -> PortResult<()> {
            Err(PortError::Storage("ro".into()))
        }
    }
    let env = TestEnv::new();
    let mut outbox = Outbox::new(env.ctx(), Arc::new(Broken));
    assert!(outbox.restore().await.is_err());
    // Persisting fails, but the message is still queued and sent; store errors are logged.
    env.smtp.fail_next(PortError::Offline("down".into()));
    assert!(outbox.submit(SendId(1), draft()).await.is_err());
    assert_eq!(outbox.run_due(&env.smtp, None, None).await.retrying, 1);
    sleep(ms(5_000)).await;
    assert_eq!(outbox.run_due(&env.smtp, None, None).await, ok());
    assert_eq!(env.drain_events(), vec![Action::SendFinished(SendId(1))]);
}

#[tokio::test(start_paused = true)]
async fn build_failure_reports_send_failed_without_retry() {
    let mut f = fixture();
    let no_recipients = Draft {
        to: vec![],
        cc: vec![],
        bcc: vec![],
        ..draft()
    };
    f.outbox.submit(SendId(1), no_recipients).await.unwrap();
    assert_eq!(f.run(caps()).await.failed, 1);
    assert!(matches!(
        f.env.drain_events().as_slice(),
        [Action::SendFailed { id: SendId(1), error }] if error.contains("no recipients")
    ));
    assert_eq!(f.outbox.pending(), 0);
    assert_eq!(f.stored(), vec![]);
    sleep(ms(600_000)).await;
    assert_eq!(f.run(caps()).await, RunSummary::default());
    assert_eq!(f.env.smtp.calls(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn sender_without_domain_falls_back_and_fails_validation() {
    let mut env = TestEnv::new();
    env.account.email = "nodomain".into();
    let mut f = fixture_with(env);
    let bad_from = Draft {
        from: Address::new("nobody"),
        ..draft()
    };
    f.outbox.submit(SendId(1), bad_from).await.unwrap();
    assert_eq!(f.run(caps()).await.failed, 1);
    assert!(matches!(
        f.env.drain_events().as_slice(),
        [Action::SendFailed { error, .. }] if error.contains("invalid address")
    ));
}

#[tokio::test(start_paused = true)]
async fn resubmitting_replaces_the_item() {
    let mut f = fixture();
    f.env.smtp.set_offline(true);
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    f.run(caps()).await;
    assert!(f.outbox.next_wakeup().unwrap() > f.env.clock.now());
    f.env.smtp.set_offline(false);
    let newer = Draft {
        subject: "Second try".into(),
        ..draft()
    };
    f.outbox.submit(SendId(1), newer).await.unwrap();
    assert_eq!(f.stored()[0].attempts, 0);
    assert_eq!(f.run(caps()).await, ok());
    let raw = String::from_utf8_lossy(&f.env.smtp.sent()[0].1).into_owned();
    assert!(raw.contains("Second try"));
}

#[tokio::test(start_paused = true)]
async fn failed_append_is_retried_without_resending() {
    let mut f = fixture();
    f.env.imap.fail_next(PortError::Transient("busy".into()));
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    let s = f.run(caps()).await;
    assert_eq!((s.succeeded, s.retrying), (1, 1));
    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
    // The delivered mail stays queued in its APPEND stage, persisted with its raw bytes.
    let stored = f.stored();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].attempts, 1);
    assert_eq!(stored[0].sent_copy.as_ref(), Some(&f.env.smtp.sent()[0].1));
    assert_eq!(f.outbox.pending(), 1);

    // Not due yet: nothing happens.
    let wake = f.outbox.next_wakeup().unwrap();
    assert!(wake > f.env.clock.now());
    assert_eq!(f.run(caps()).await, RunSummary::default());
    let wait = wake.as_millis() - f.env.clock.now().as_millis();
    sleep(ms(wait.unsigned_abs())).await;

    assert_eq!(f.run(caps()).await, RunSummary::default(), "no new send");
    assert_eq!(f.env.smtp.sent().len(), 1, "SMTP is not repeated");
    assert_eq!(f.env.imap.uids("Sent"), vec![1]);
    assert_eq!(f.env.drain_events(), vec![], "no second SendFinished");
    assert_eq!(f.stored(), vec![]);
    assert_eq!(f.outbox.pending(), 0);
}

#[tokio::test(start_paused = true)]
async fn offline_append_retries_until_the_session_is_back() {
    let mut f = fixture();
    f.env.imap.set_offline(true);
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    f.run(caps()).await;
    for _ in 0..3 {
        let wake = f.outbox.next_wakeup().unwrap();
        sleep(ms(
            (wake.as_millis() - f.env.clock.now().as_millis()).unsigned_abs()
        ))
        .await;
        let s = f.run(caps()).await;
        assert_eq!(s.retrying, 1);
    }
    f.env.imap.set_offline(false);
    let wake = f.outbox.next_wakeup().unwrap();
    sleep(ms(
        (wake.as_millis() - f.env.clock.now().as_millis()).unsigned_abs()
    ))
    .await;
    f.run(caps()).await;
    assert_eq!(f.env.smtp.sent().len(), 1);
    assert_eq!(f.env.imap.uids("Sent"), vec![1]);
    assert_eq!(f.stored(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn permanent_append_failure_is_dropped_without_resending() {
    let mut f = fixture();
    f.env
        .imap
        .fail_next(PortError::Permanent("NO [OVERQUOTA]".into()));
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    assert_eq!(f.run(caps()).await, ok());
    assert_eq!(f.stored(), vec![]);
    assert_eq!(f.outbox.next_wakeup(), None);
    assert_eq!(f.run(caps()).await, RunSummary::default());
    assert_eq!(f.env.smtp.sent().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn append_gives_up_after_the_transient_limit() {
    let mut env = TestEnv::new();
    env.settings.max_transient_attempts = 2;
    let mut f = fixture_with(env);
    f.env.imap.fail_always(PortError::Transient("busy".into()));
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    f.run(caps()).await;
    let wake = f.outbox.next_wakeup().unwrap();
    sleep(ms(
        (wake.as_millis() - f.env.clock.now().as_millis()).unsigned_abs()
    ))
    .await;
    assert_eq!(f.run(caps()).await, RunSummary::default());
    assert_eq!(f.stored(), vec![]);
    assert_eq!(f.env.smtp.sent().len(), 1);
    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
}

#[tokio::test(start_paused = true)]
async fn pending_append_survives_a_restart_without_resending() {
    let mut f = fixture();
    f.env.imap.fail_next(PortError::Transient("busy".into()));
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    f.run(caps()).await;
    f.env.drain_events();
    // "Restart": a new outbox over the same store; the SMTP side already has the mail.
    let mut again = Outbox::new(f.env.ctx(), Arc::new(f.store.clone()));
    assert_eq!(again.restore().await.unwrap(), 1);
    let imap: &dyn ImapPort = &f.env.imap;
    let s = again.run_due(&f.env.smtp, Some(imap), Some(&caps())).await;
    assert_eq!(s, RunSummary::default());
    assert_eq!(f.env.smtp.sent().len(), 1, "mail is not sent twice");
    assert_eq!(f.env.imap.uids("Sent"), vec![1]);
    assert_eq!(f.env.drain_events(), vec![]);
    assert_eq!(f.stored(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn unsent_mail_survives_a_restart_and_is_sent_once() {
    let mut f = fixture();
    f.env.smtp.set_offline(true);
    f.outbox.submit(SendId(1), draft()).await.unwrap();
    f.run(caps()).await;
    assert_eq!(f.stored().len(), 1);
    drop(f.outbox);
    f.env.smtp.set_offline(false);
    let mut again = Outbox::new(f.env.ctx(), Arc::new(f.store.clone()));
    assert_eq!(again.restore().await.unwrap(), 1);
    let imap: &dyn ImapPort = &f.env.imap;
    assert_eq!(
        again.run_due(&f.env.smtp, Some(imap), Some(&caps())).await,
        ok()
    );
    assert_eq!(f.env.smtp.sent().len(), 1);
    assert_eq!(f.env.drain_events(), vec![Action::SendFinished(SendId(1))]);
}
