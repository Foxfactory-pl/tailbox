//! Folder sync and `sync_all`.

use super::*;
use crate::engine::SyncReport;
use tailbox_core::{MailRepository, Mailbox, MailboxRole, PortError};

#[tokio::test(start_paused = true)]
async fn sync_folders_assigns_roles_and_keeps_sync_state() {
    let mut env = env();
    env.imap.add_noselect_mailbox("[Gmail]");
    env.imap.add_mailbox("Wysłane", None);
    env.account.special_folders = vec![(MailboxRole::Archive, "Old".into())];
    env.imap.add_mailbox("Old", None);
    let eng = engine(&env);
    // A folder known from an earlier sync keeps its state (and gets its role refreshed).
    let mut stored = Mailbox::new(acc(), "INBOX", MailboxRole::Other);
    stored.uidvalidity = 7;
    stored.uidnext = 42;
    stored.highestmodseq = Some(9);
    env.repo.upsert_mailboxes(&[stored]).unwrap();

    let mbs = eng.sync_folders().await.unwrap();

    assert_eq!(env.imap.commands(), ["LIST"]);
    let roles: Vec<(&str, MailboxRole)> = mbs.iter().map(|m| (m.path.as_str(), m.role)).collect();
    assert_eq!(
        roles,
        [
            ("Archive", MailboxRole::Archive),
            ("Drafts", MailboxRole::Drafts),
            ("INBOX", MailboxRole::Inbox),
            ("Junk", MailboxRole::Junk),
            ("Old", MailboxRole::Archive),
            ("Sent", MailboxRole::Sent),
            ("Trash", MailboxRole::Trash),
            ("Wysłane", MailboxRole::Other), // Sent is taken by SPECIAL-USE
        ]
    );
    let inbox = mbs.iter().find(|m| m.path == "INBOX").unwrap();
    assert_eq!(
        (inbox.uidvalidity, inbox.uidnext, inbox.highestmodseq),
        (7, 42, Some(9))
    );
    assert_eq!(env.repo.mailboxes(&acc()).unwrap(), mbs);
}

#[tokio::test(start_paused = true)]
async fn sync_folders_propagates_errors() {
    let env = env();
    let eng = engine(&env);
    env.imap.fail_next(PortError::Offline("x".into()));
    assert!(eng.sync_folders().await.is_err());
    env.repo.fail_next(PortError::Storage("x".into()));
    assert!(eng.sync_folders().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn sync_all_syncs_inbox_first_then_every_folder() {
    let env = env();
    fill(&env, "INBOX", 2);
    fill(&env, "Archive", 1);
    let eng = engine(&env);

    let r = eng.sync_all(true).await.unwrap();

    let paths: Vec<&str> = r.mailboxes.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(
        paths,
        ["INBOX", "Archive", "Drafts", "Junk", "Sent", "Trash"]
    );
    assert!(r.skipped.is_empty());
    assert_eq!(r.mailboxes[0].new, 2);
    let selects = cmds(&env, "SELECT");
    assert_eq!(selects[0], "SELECT INBOX");
    assert_eq!(selects.len(), 6);
    // One event per folder (first sync), all complete.
    let ev = synced(&env.drain_events());
    assert_eq!(ev.len(), 6);
    assert!(ev.iter().all(|e| e.end_reached && !e.new_mail));
}

#[tokio::test(start_paused = true)]
async fn sync_all_skips_permanent_failures_and_aborts_on_retryable() {
    let env = env();
    let (eng, faulty) = faulty_engine(&env, caps());
    faulty.fail("select Sent", PortError::NotFound("Sent".into()));
    faulty.fail("select Junk", PortError::Permanent("nope".into()));

    let r = eng.sync_all(false).await.unwrap();
    assert_eq!(r.mailboxes.len(), 4);
    assert_eq!(
        r.skipped,
        [
            ("Junk".to_owned(), PortError::Permanent("nope".into())),
            ("Sent".to_owned(), PortError::NotFound("Sent".into())),
        ]
    );

    faulty.fail("select Drafts", PortError::Offline("gone".into()));
    assert_eq!(
        eng.sync_all(false).await,
        Err(PortError::Offline("gone".into()))
    );
    faulty.fail("select INBOX", PortError::Auth("bad".into()));
    assert!(matches!(eng.sync_all(false).await, Err(PortError::Auth(_))));
    env.imap.fail_next(PortError::Transient("list".into()));
    assert!(eng.sync_all(false).await.is_err());
    assert_eq!(SyncReport::default().mailboxes.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn engine_reports_its_capabilities_and_debug() {
    let env = env();
    let caps = Capabilities {
        gmail: true,
        ..caps()
    };
    let eng = engine_with(&env, caps);
    assert_eq!(eng.capabilities(), caps);
    assert!(format!("{eng:?}").contains("acc"));
}
