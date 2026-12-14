//! Integration tests against real servers in Docker (`cargo xtask it`, see `tests/it/README.md`).
//!
//! Every test is `#[ignore]`d so the fast unit suite never runs it, and returns early when
//! `TAILBOX_IT_CA` (the throw-away CA certificate written by `cargo xtask it`) is not set.
//! Dovecot accepts any user name with the password `itpass`, so each test logs in as its own
//! user and starts from an empty mailbox.
#![allow(clippy::unwrap_used, clippy::print_stderr, missing_docs)]

use std::sync::Arc;
use std::time::Duration;
use tailbox_core::testing::FakeAuthProvider;
use tailbox_core::{
    Credentials, Envelope, Flags, ImapPort, MailboxRole, Secret, Security, ServerCfg, SmtpPort,
};
use tailbox_sync::connect::{IdleEvent, ImapConnector};
use tailbox_sync::imap::{TlsImapConnector, certs_from_pem};
use tailbox_sync::smtp::LettreSmtp;

const PASSWORD: &str = "itpass";

fn ca_pem() -> Option<Vec<u8>> {
    let path = std::env::var_os("TAILBOX_IT_CA")?;
    Some(std::fs::read(path).expect("TAILBOX_IT_CA is readable"))
}

fn port(var: &str, default: u16) -> u16 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn auth(user: &str, password: &str) -> Arc<FakeAuthProvider> {
    Arc::new(FakeAuthProvider::with_credentials(Credentials::Password {
        user: user.into(),
        password: Secret::new(password),
    }))
}

pub(crate) fn dovecot(user: &str, security: Security, ca: &[u8]) -> TlsImapConnector {
    let port = match security {
        Security::Tls => port("TAILBOX_IT_IMAPS_PORT", 19993),
        Security::StartTls => port("TAILBOX_IT_IMAP_PORT", 19143),
    };
    TlsImapConnector::new(
        ServerCfg {
            host: "localhost".into(),
            port,
            security,
        },
        auth(user, PASSWORD),
    )
    .with_extra_roots(certs_from_pem(ca).unwrap())
}

/// Unique user per test run, so reruns against a long-lived container start empty.
pub(crate) fn user(name: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{name}-{nanos}")
}

pub(crate) fn message(subject: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Ann <ann@example.com>\r\nTo: bob@example.com\r\nSubject: {subject}\r\n\
         Date: Thu, 07 Dec 2026 10:00:00 +0000\r\nMessage-ID: <{subject}@example.com>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

macro_rules! require_servers {
    () => {
        match ca_pem() {
            Some(ca) => ca,
            None => {
                eprintln!("TAILBOX_IT_CA not set: run through `cargo xtask it`");
                return;
            }
        }
    };
}

#[tokio::test]
#[ignore = "needs Docker servers: cargo xtask it"]
async fn dovecot_tls_and_starttls_connect_with_capabilities() {
    let ca = require_servers!();
    for security in [Security::Tls, Security::StartTls] {
        let imap = dovecot(&user("caps"), security, &ca)
            .connect()
            .await
            .unwrap();
        let caps = imap.capabilities().await.unwrap();
        assert!(caps.condstore && caps.qresync && caps.move_ext, "{caps:?}");
        assert!(caps.uidplus && caps.special_use && caps.idle && !caps.gmail);
    }
}

#[tokio::test]
#[ignore = "needs Docker servers: cargo xtask it"]
async fn dovecot_rejects_a_wrong_password() {
    let ca = require_servers!();
    let provider = auth("x", "wrong");
    let connector = TlsImapConnector::new(
        ServerCfg {
            host: "localhost".into(),
            port: port("TAILBOX_IT_IMAPS_PORT", 19993),
            security: Security::Tls,
        },
        provider.clone(),
    )
    .with_extra_roots(certs_from_pem(&ca).unwrap());
    let err = connector.connect().await.err().unwrap();
    assert!(matches!(err, tailbox_core::PortError::Auth(_)), "{err:?}");
    assert_eq!(provider.invalidate_count(), 1);
}

#[tokio::test]
#[ignore = "needs Docker servers: cargo xtask it"]
async fn dovecot_without_the_test_ca_is_refused() {
    let _ = require_servers!();
    let connector = TlsImapConnector::new(
        ServerCfg {
            host: "localhost".into(),
            port: port("TAILBOX_IT_IMAPS_PORT", 19993),
            security: Security::Tls,
        },
        auth("x", PASSWORD),
    );
    assert!(connector.connect().await.is_err());
}

#[tokio::test]
#[ignore = "needs Docker servers: cargo xtask it"]
async fn dovecot_folders_append_flags_move_and_vanished() {
    let ca = require_servers!();
    let imap = dovecot(&user("ops"), Security::Tls, &ca)
        .connect()
        .await
        .unwrap();

    let folders = imap.list_mailboxes().await.unwrap();
    let role = |p: &str| folders.iter().find(|f| f.path == p).and_then(|f| f.role);
    assert_eq!(role("Trash"), Some(MailboxRole::Trash));
    assert_eq!(role("Sent"), Some(MailboxRole::Sent));
    assert_eq!(role("Archive"), Some(MailboxRole::Archive));

    let a = imap
        .append("INBOX", Flags::EMPTY, &message("a", "first"))
        .await
        .unwrap()
        .unwrap();
    let b = imap
        .append("INBOX", Flags::SEEN, &message("b", "second"))
        .await
        .unwrap()
        .unwrap();
    let c = imap
        .append("INBOX", Flags::EMPTY, &message("c", "third"))
        .await
        .unwrap()
        .unwrap();
    let status = imap.select("INBOX").await.unwrap();
    assert_eq!(status.exists, 3);
    let modseq = status.highestmodseq.unwrap();
    assert_eq!(imap.list_uids("INBOX").await.unwrap(), vec![a, b, c]);

    let headers = imap.fetch_headers("INBOX", &[a, b]).await.unwrap();
    assert_eq!(headers.len(), 2);
    assert!(String::from_utf8_lossy(&headers[0].header).contains("Subject: a"));
    assert_eq!(headers[1].flags, Flags::SEEN);
    let texts = imap.fetch_text_parts("INBOX", &[a, c]).await.unwrap();
    assert_eq!(texts.len(), 2);
    assert!(String::from_utf8_lossy(&texts[1].1).contains("third"));

    imap.store_flags("INBOX", &[a], Flags::FLAGGED, Flags::EMPTY)
        .await
        .unwrap();
    imap.move_messages("INBOX", &[b], "Trash").await.unwrap();
    let changes = imap.fetch_changes_since("INBOX", modseq).await.unwrap();
    assert!(changes.flags.contains(&(a, Flags::FLAGGED)), "{changes:?}");
    assert_eq!(changes.vanished, Some(vec![b]));
    assert_eq!(imap.list_uids("Trash").await.unwrap().len(), 1);

    imap.expunge("INBOX", &[c]).await.unwrap();
    assert_eq!(imap.list_uids("INBOX").await.unwrap(), vec![a]);
    assert!(
        imap.fetch_raw("INBOX", a)
            .await
            .unwrap()
            .ends_with(b"first\r\n")
    );
}

#[tokio::test]
#[ignore = "needs Docker servers: cargo xtask it"]
async fn dovecot_idle_reports_new_mail() {
    let ca = require_servers!();
    let name = user("idle");
    let connector = dovecot(&name, Security::Tls, &ca);
    let mut idle = connector.connect_idle("INBOX").await.unwrap();
    let writer = connector.connect().await.unwrap();
    let wait = tokio::spawn(async move { idle.wait(Duration::from_secs(20)).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    writer
        .append("INBOX", Flags::EMPTY, &message("new", "hi"))
        .await
        .unwrap();
    assert_eq!(wait.await.unwrap().unwrap(), IdleEvent::Changed);
}

#[tokio::test]
#[ignore = "needs Docker servers: cargo xtask it"]
async fn greenmail_send_arrives() {
    let ca = require_servers!();
    let smtp = LettreSmtp::new(
        ServerCfg {
            host: "localhost".into(),
            port: port("TAILBOX_IT_SMTPS_PORT", 13465),
            security: Security::Tls,
        },
        auth("it@example.com", PASSWORD),
    )
    .with_extra_root_pem(&ca)
    .unwrap();
    let subject = user("sent");
    smtp.send(
        &Envelope {
            from: "it@example.com".into(),
            recipients: vec!["it@example.com".into()],
        },
        &message(&subject, "via smtp"),
    )
    .await
    .unwrap();

    let reader = TlsImapConnector::new(
        ServerCfg {
            host: "localhost".into(),
            port: port("TAILBOX_IT_GM_IMAPS_PORT", 13993),
            security: Security::Tls,
        },
        auth("it@example.com", PASSWORD),
    )
    .with_extra_roots(certs_from_pem(&ca).unwrap())
    .connect()
    .await
    .unwrap();
    let mut found = false;
    for _ in 0..50 {
        let uids = reader.list_uids("INBOX").await.unwrap();
        let headers = reader.fetch_headers("INBOX", &uids).await.unwrap();
        if headers
            .iter()
            .any(|h| String::from_utf8_lossy(&h.header).contains(&subject))
        {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(found, "sent message did not arrive in GreenMail");
}

// ---- engine and op executor against Dovecot ----------------------------------------------------

mod engine {
    use super::*;
    use tailbox_core::testing::{FakeBodyCache, FakeRepository, FakeSearchIndex};
    use tailbox_core::{
        Account, AccountId, Action, AuthKind, Capabilities, MailRepository, OpId, OpKind,
        PendingOp, SearchIndex, Timestamp, parse_query,
    };
    use tailbox_sync::context::{AccountContext, EventSink, PauseSwitch};
    use tailbox_sync::engine::{IndexStep, SyncEngine};
    use tailbox_sync::ops::OpExecutor;
    use tailbox_sync::settings::SyncSettings;
    use tailbox_sync::time::TokioClock;

    struct Env {
        imap: Arc<dyn ImapPort>,
        caps: Capabilities,
        repo: FakeRepository,
        index: FakeSearchIndex,
        ctx: AccountContext,
        rx: async_channel::Receiver<Action>,
    }

    async fn env(name: &str, ca: &[u8]) -> Env {
        let user = user(name);
        let imap = dovecot(&user, Security::Tls, ca).connect().await.unwrap();
        let caps = imap.capabilities().await.unwrap();
        let (events, rx) = EventSink::channel();
        let repo = FakeRepository::new();
        let index = FakeSearchIndex::new();
        let server = ServerCfg {
            host: "localhost".into(),
            port: 993,
            security: Security::Tls,
        };
        let ctx = AccountContext {
            account: Account {
                id: AccountId::new(user.clone()),
                display_name: user.clone(),
                email: format!("{user}@example.com"),
                imap: server.clone(),
                smtp: server,
                auth: AuthKind::Password,
                special_folders: Vec::new(),
            },
            repo: Arc::new(repo.clone()),
            index: Arc::new(index.clone()),
            cache: Arc::new(FakeBodyCache::new()),
            clock: Arc::new(TokioClock::starting_at(Timestamp::from_secs(1_800_000_000))),
            events,
            settings: SyncSettings {
                index_batch: 7,
                initial_headers: 5,
                header_batch: 6,
                index_throttle: Duration::ZERO,
                ..SyncSettings::default()
            },
            pause: PauseSwitch::new().gate(),
        };
        Env {
            imap,
            caps,
            repo,
            index,
            ctx,
            rx,
        }
    }

    #[tokio::test]
    #[ignore = "needs Docker servers: cargo xtask it"]
    async fn full_sync_backfill_index_and_incremental() {
        let ca = require_servers!();
        let e = env("sync", &ca).await;
        for i in 0..20 {
            let body = if i == 3 {
                "zażółć gęślą jaźń"
            } else {
                "plain"
            };
            e.imap
                .append("INBOX", Flags::EMPTY, &message(&format!("m{i}"), body))
                .await
                .unwrap();
        }
        let engine = SyncEngine::new(e.ctx.clone(), e.imap.clone(), e.caps);
        engine.sync_all(false).await.unwrap();
        let account = e.ctx.account.id.clone();
        assert_eq!(e.repo.uids(&account, "INBOX").unwrap().len(), 5);
        while engine.backfill_step().await.unwrap() {}
        assert_eq!(e.repo.uids(&account, "INBOX").unwrap().len(), 20);

        loop {
            match engine.index_step().await.unwrap() {
                IndexStep::Done => break,
                IndexStep::Indexed { .. } => {}
                IndexStep::Paused => panic!("not paused"),
            }
        }
        assert_eq!(e.index.len(), 20);
        let hits = e.index.search(&parse_query("zazolc"), 10).unwrap();
        assert_eq!(hits.len(), 1, "diacritic-insensitive body search");

        // incremental: one new message, one remote flag change, one remote expunge
        let other = super::dovecot(account.as_str(), Security::Tls, &ca)
            .connect()
            .await
            .unwrap();
        let uids = other.list_uids("INBOX").await.unwrap();
        other
            .store_flags("INBOX", &[uids[0]], Flags::SEEN, Flags::EMPTY)
            .await
            .unwrap();
        other.expunge("INBOX", &[uids[1]]).await.unwrap();
        other
            .append("INBOX", Flags::EMPTY, &message("late", "arrived later"))
            .await
            .unwrap();
        while e.rx.try_recv().is_ok() {}
        let report = engine.sync_mailbox("INBOX", true).await.unwrap();
        assert_eq!((report.new, report.removed), (1, 1), "{report:?}");
        assert!(report.changed >= 1, "{report:?}");
        assert_eq!(e.repo.uids(&account, "INBOX").unwrap().len(), 20);
        assert_eq!(
            e.index.search(&parse_query("arrived"), 10).unwrap().len(),
            1
        );
        let synced = std::iter::from_fn(|| e.rx.try_recv().ok())
            .any(|a| matches!(a, Action::HeadersSynced { new_mail: true, .. }));
        assert!(synced);
    }

    #[tokio::test]
    #[ignore = "needs Docker servers: cargo xtask it"]
    async fn ops_move_to_trash_and_archive() {
        let ca = require_servers!();
        let e = env("move", &ca).await;
        for i in 0..3 {
            e.imap
                .append("INBOX", Flags::EMPTY, &message(&format!("o{i}"), "x"))
                .await
                .unwrap();
        }
        let engine = SyncEngine::new(e.ctx.clone(), e.imap.clone(), e.caps);
        engine.sync_all(false).await.unwrap();
        let account = e.ctx.account.id.clone();
        let rows = e.repo.messages(&account, "INBOX", 10, 0).unwrap();
        assert_eq!(rows.len(), 3);

        let mut ops = OpExecutor::new(e.ctx.clone());
        let now = e.ctx.clock.now();
        let op = |id, kind, i: usize| PendingOp {
            id: OpId(id),
            kind,
            targets: vec![rows[i].id.clone()],
            not_before: now,
            attempts: 0,
        };
        ops.enqueue(op(1, OpKind::Delete, 0)).await.unwrap();
        ops.enqueue(op(2, OpKind::Archive, 1)).await.unwrap();
        ops.enqueue(op(3, OpKind::MarkRead(true), 2)).await.unwrap();
        ops.enqueue(op(4, OpKind::Spam, 2)).await.unwrap();
        ops.cancel(OpId(4)).await.unwrap(); // undone: must never reach the server
        for id in 1..=3 {
            ops.release(OpId(id));
        }
        let summary = ops.run_due(e.imap.as_ref(), &e.caps).await;
        assert_eq!(summary.succeeded, 3, "{summary:?}");
        assert_eq!(e.imap.list_uids("Trash").await.unwrap().len(), 1);
        assert_eq!(e.imap.list_uids("Archive").await.unwrap().len(), 1);
        assert_eq!(e.imap.list_uids("Junk").await.unwrap().len(), 0);
        let inbox = e.imap.list_uids("INBOX").await.unwrap();
        assert_eq!(inbox.len(), 1);
        let h = e.imap.fetch_headers("INBOX", &inbox).await.unwrap();
        assert_eq!(h[0].flags, Flags::SEEN);
        assert_eq!(e.repo.pending_ops().unwrap(), Vec::new());
    }
}

// ---- the whole runtime, as the app drives it ---------------------------------------------------

mod runtime {
    use super::*;
    use tailbox_core::testing::{FakeBodyCache, FakeRepository, FakeSearchIndex};
    use tailbox_core::{
        Account, AccountId, Action, AuthKind, Clock, Effect, OpId, OpKind, PendingOp, Timestamp,
    };
    use tailbox_sync::outbox::MemoryOutbox;
    use tailbox_sync::runtime::{AccountWiring, RuntimeDeps, SyncRuntime};
    use tailbox_sync::settings::SyncSettings;
    use tailbox_sync::time::TokioClock;

    async fn next(
        rx: &async_channel::Receiver<Action>,
        what: &str,
        mut pred: impl FnMut(&Action) -> bool,
    ) -> Action {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Ok(a)) if pred(&a) => return a,
                Ok(Ok(_)) => {}
                _ => panic!("timed out waiting for {what}"),
            }
        }
    }

    #[tokio::test]
    #[ignore = "needs Docker servers: cargo xtask it"]
    async fn runtime_sync_idle_and_delete_end_to_end() {
        let ca = require_servers!();
        let name = user("rt");
        let seed = dovecot(&name, Security::Tls, &ca).connect().await.unwrap();
        for i in 0..3 {
            seed.append("INBOX", Flags::EMPTY, &message(&format!("r{i}"), "hello"))
                .await
                .unwrap();
        }
        let clock = Arc::new(TokioClock::starting_at(Timestamp::from_secs(1_800_000_000)));
        let index = FakeSearchIndex::new();
        let (runtime, rx) = SyncRuntime::start(RuntimeDeps {
            repo: Arc::new(FakeRepository::new().with_index(index.clone())),
            index: Arc::new(index),
            cache: Arc::new(FakeBodyCache::new()),
            clock: clock.clone(),
            outbox: Arc::new(MemoryOutbox::default()),
            settings: SyncSettings {
                index_throttle: Duration::ZERO,
                ..SyncSettings::default()
            },
        });
        let handle = runtime.handle();
        let id = AccountId::new(name.clone());
        let server = ServerCfg {
            host: "localhost".into(),
            port: 19993,
            security: Security::Tls,
        };
        handle.add_account(AccountWiring {
            account: Account {
                id: id.clone(),
                display_name: name.clone(),
                email: format!("{name}@example.com"),
                imap: server.clone(),
                smtp: server,
                auth: AuthKind::Password,
                special_folders: Vec::new(),
            },
            imap: Arc::new(dovecot(&name, Security::Tls, &ca)),
            smtp: Arc::new(tailbox_core::testing::FakeSmtp::new()),
        });
        assert!(handle.apply(Effect::Sync(id.clone())).is_ok());

        let Action::HeadersSynced { messages, .. } = next(&rx, "INBOX sync", |a| {
            matches!(a, Action::HeadersSynced { mailbox, messages, .. }
                if mailbox == "INBOX" && messages.len() == 3)
        })
        .await
        else {
            unreachable!()
        };
        next(&rx, "index done", |a| {
            matches!(a, Action::IndexProgress { done, total, .. } if done == total && *total >= 3)
        })
        .await;

        // IDLE: a message delivered by another client shows up as new mail
        tokio::time::sleep(Duration::from_millis(500)).await;
        seed.append("INBOX", Flags::EMPTY, &message("pushed", "via idle"))
            .await
            .unwrap();
        next(&rx, "IDLE new mail", |a| {
            matches!(a, Action::HeadersSynced { new_mail: true, messages, .. } if messages.len() == 1)
        })
        .await;

        // delete through the op queue: EnqueueOp, then ExecuteOp once the window is over
        let op = PendingOp {
            id: OpId(1),
            kind: OpKind::Delete,
            targets: vec![messages[0].id.clone()],
            not_before: clock.now().plus_millis(200),
            attempts: 0,
        };
        assert!(handle.apply(Effect::EnqueueOp(op)).is_ok());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(handle.apply(Effect::ExecuteOp(OpId(1))).is_ok());
        next(&rx, "op success", |a| {
            matches!(a, Action::OpSucceeded(OpId(1)))
        })
        .await;
        assert_eq!(seed.list_uids("Trash").await.unwrap().len(), 1);
        assert_eq!(seed.list_uids("INBOX").await.unwrap().len(), 3);

        runtime.shutdown().await;
    }

    /// DESIGN.md §7 M6: mail delivered to the INBOX reaches the app as a new-mail event within
    /// 5 s, pushed by IDLE (not found by a poll: the poll interval is minutes).
    #[tokio::test]
    #[ignore = "needs Docker servers: cargo xtask it"]
    async fn idle_delivers_a_new_mail_event_within_five_seconds() {
        let ca = require_servers!();
        let name = user("idle5");
        let seed = dovecot(&name, Security::Tls, &ca).connect().await.unwrap();
        seed.append("INBOX", Flags::EMPTY, &message("old", "already here"))
            .await
            .unwrap();
        let index = FakeSearchIndex::new();
        let (runtime, rx) = SyncRuntime::start(RuntimeDeps {
            repo: Arc::new(FakeRepository::new().with_index(index.clone())),
            index: Arc::new(index),
            cache: Arc::new(FakeBodyCache::new()),
            clock: Arc::new(TokioClock::starting_at(Timestamp::from_secs(1_800_000_000))),
            outbox: Arc::new(MemoryOutbox::default()),
            settings: SyncSettings {
                index_throttle: Duration::ZERO,
                idle: true,
                ..SyncSettings::default()
            },
        });
        let handle = runtime.handle();
        let id = AccountId::new(name.clone());
        let server = ServerCfg {
            host: "localhost".into(),
            port: 19993,
            security: Security::Tls,
        };
        handle.add_account(AccountWiring {
            account: Account {
                id: id.clone(),
                display_name: name.clone(),
                email: format!("{name}@example.com"),
                imap: server.clone(),
                smtp: server,
                auth: AuthKind::Password,
                special_folders: Vec::new(),
            },
            imap: Arc::new(dovecot(&name, Security::Tls, &ca)),
            smtp: Arc::new(tailbox_core::testing::FakeSmtp::new()),
        });
        assert!(handle.apply(Effect::Sync(id)).is_ok());
        next(&rx, "first INBOX sync", |a| {
            matches!(a, Action::HeadersSynced { mailbox, new_mail: false, .. } if mailbox == "INBOX")
        })
        .await;
        // let the IDLE connection settle
        tokio::time::sleep(Duration::from_secs(1)).await;

        let started = tokio::time::Instant::now();
        seed.append("INBOX", Flags::EMPTY, &message("fresh", "pushed"))
            .await
            .unwrap();
        let Action::HeadersSynced { messages, .. } = next(&rx, "IDLE new mail", |a| {
            matches!(a, Action::HeadersSynced { new_mail: true, .. })
        })
        .await
        else {
            unreachable!()
        };
        let took = started.elapsed();
        assert!(took < Duration::from_secs(5), "new mail took {took:?}");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].subject, "fresh");

        runtime.shutdown().await;
    }
}
