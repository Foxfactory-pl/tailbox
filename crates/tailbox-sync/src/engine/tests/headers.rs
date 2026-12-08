//! Header, flag, expunge and back-fill sync.

use super::*;
use crate::engine::{MailboxReport, NEW_RANGE_MAX};
use tailbox_core::{Flags, MailRepository, MailboxRole, PortError};

fn report(new: usize, changed: usize, removed: usize, needs_backfill: bool) -> MailboxReport {
    MailboxReport {
        path: "INBOX".into(),
        new,
        changed,
        removed,
        uidvalidity_reset: false,
        needs_backfill,
    }
}

fn inbox(env: &TestEnv) -> tailbox_core::Mailbox {
    env.repo
        .mailboxes(&acc())
        .unwrap()
        .into_iter()
        .find(|m| m.path == "INBOX")
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn first_sync_of_fresh_account() {
    let env = env();
    fill(&env, "INBOX", 5);
    let eng = engine(&env);
    eng.sync_folders().await.unwrap();
    env.imap.clear_commands();

    let r = eng.sync_mailbox("INBOX", true).await.unwrap();

    assert_eq!(r, report(3, 0, 0, true));
    assert_eq!(
        env.imap.commands(),
        [
            "SELECT INBOX",
            "UID SEARCH ALL INBOX",
            "UID FETCH INBOX 3,4,5 HEADERS"
        ]
    );
    assert_eq!(env.repo.uids(&acc(), "INBOX").unwrap(), [3, 4, 5]);
    let mb = inbox(&env);
    assert_eq!(
        (mb.uidvalidity, mb.uidnext, mb.highestmodseq),
        (1, 6, Some(6))
    );
    let events = env.drain_events();
    assert_eq!(
        synced(&events),
        [Synced {
            mailbox: "INBOX".into(),
            uids: vec![5, 4, 3],
            removed: vec![],
            end_reached: false,
            new_mail: false, // a first sync is never "new mail"
        }]
    );
    let row = &synced_rows(&events)[0];
    assert_eq!(row.subject, "Message 5");
    assert_eq!(row.from.as_ref().unwrap().email, "alice@example.com");
    assert_eq!(row.to.len(), 2);
    assert_eq!(row.id, id("INBOX", 1, 5));
}

#[tokio::test(start_paused = true)]
async fn first_sync_of_empty_folder_still_emits() {
    let env = env();
    let eng = engine(&env);
    let r = eng.sync_mailbox("Sent", false).await.unwrap();
    assert_eq!(r.new, 0);
    assert!(!r.needs_backfill);
    assert_eq!(env.imap.commands(), ["SELECT Sent", "UID SEARCH ALL Sent"]);
    let ev = synced(&env.drain_events());
    assert_eq!(ev.len(), 1);
    assert!(ev[0].end_reached && ev[0].uids.is_empty());
    // A folder unknown to the repository gets its role guessed and is stored.
    let mbs = env.repo.mailboxes(&acc()).unwrap();
    assert_eq!(mbs[0].path, "Sent");
    assert_eq!(mbs[0].role, MailboxRole::Sent);

    // Nothing changed: one SELECT, no event.
    env.imap.clear_commands();
    let r = eng.sync_mailbox("Sent", true).await.unwrap();
    assert_eq!((r.new, r.changed, r.removed), (0, 0, 0));
    assert_eq!(env.imap.commands(), ["SELECT Sent"]);
    assert!(env.drain_events().is_empty());
}

#[tokio::test(start_paused = true)]
async fn attachments_from_bodystructure_are_kept() {
    let env = env();
    env.imap.add_message(
        "INBOX",
        b"Subject: a\r\nContent-Disposition: attachment; filename=x.pdf\r\n\r\nxx",
        Flags::EMPTY,
    );
    let eng = engine(&env);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    let rows = synced_rows(&env.drain_events());
    assert!(rows[0].has_attachments);
}

#[tokio::test(start_paused = true)]
async fn incremental_sync_with_condstore() {
    let env = env();
    fill(&env, "INBOX", 3);
    let eng = engine(&env);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    let modseq = inbox(&env).highestmodseq.unwrap();
    env.drain_events();
    env.imap.clear_commands();

    // New mail, a remote flag change and a remote expunge.
    fill(&env, "INBOX", 2);
    env.imap.set_flags_remote("INBOX", 1, Flags::SEEN);
    env.imap.expunge_remote("INBOX", &[2]);
    let r = eng.sync_mailbox("INBOX", true).await.unwrap();

    assert_eq!(r, report(2, 1, 1, false));
    assert_eq!(
        env.imap.commands(),
        [
            "SELECT INBOX".to_owned(),
            "UID FETCH INBOX 4,5 HEADERS".to_owned(),
            format!("UID FETCH INBOX FLAGS CHANGEDSINCE {modseq}"),
            // EXISTS (4) != cached + new (5): diff the UID sets to find the expunge.
            "UID SEARCH ALL INBOX".to_owned(),
        ]
    );
    assert_eq!(
        synced(&env.drain_events()),
        [Synced {
            mailbox: "INBOX".into(),
            uids: vec![5, 4, 1],
            removed: vec![2],
            end_reached: true,
            new_mail: true,
        }]
    );
    assert_eq!(env.repo.uids(&acc(), "INBOX").unwrap(), [1, 3, 4, 5]);
    let row = env.repo.get_messages(&[id("INBOX", 1, 1)]).unwrap();
    assert_eq!(row[0].flags, Flags::SEEN);
    assert_eq!(inbox(&env).uidnext, 6);

    // Unchanged HIGHESTMODSEQ and EXISTS: only SELECT, no event.
    env.imap.clear_commands();
    eng.sync_mailbox("INBOX", true).await.unwrap();
    assert_eq!(env.imap.commands(), ["SELECT INBOX"]);
    assert!(env.drain_events().is_empty());

    // Only a flag change: an event without new_mail, and no UID SEARCH.
    env.imap.set_flags_remote("INBOX", 3, Flags::FLAGGED);
    env.imap.clear_commands();
    let r = eng.sync_mailbox("INBOX", true).await.unwrap();
    assert_eq!(r, report(0, 1, 0, false));
    assert_eq!(env.imap.commands().len(), 2);
    let ev = synced(&env.drain_events());
    assert_eq!(ev[0].uids, [3]);
    assert!(!ev[0].new_mail);

    // A flag "change" to the same value is not reported.
    env.imap.set_flags_remote("INBOX", 3, Flags::FLAGGED);
    eng.sync_mailbox("INBOX", true).await.unwrap();
    assert!(env.drain_events().is_empty());
}

#[tokio::test(start_paused = true)]
async fn incremental_sync_without_condstore_uses_chunked_flags() {
    let env = env();
    let caps = Capabilities {
        condstore: false,
        ..caps()
    };
    fill(&env, "INBOX", 3);
    let eng = engine_with(&env, caps);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    assert_eq!(inbox(&env).highestmodseq, None);
    env.drain_events();
    env.imap.clear_commands();

    fill(&env, "INBOX", 1);
    env.imap
        .set_flags_remote("INBOX", 3, Flags::SEEN | Flags::ANSWERED);
    env.imap.expunge_remote("INBOX", &[2]);
    let r = eng.sync_mailbox("INBOX", true).await.unwrap();

    assert_eq!(r, report(1, 1, 1, false));
    assert_eq!(
        env.imap.commands(),
        [
            "SELECT INBOX",
            "UID FETCH INBOX 4 HEADERS",
            "UID FETCH INBOX 1,2 FLAGS",
            "UID FETCH INBOX 3 FLAGS",
            "UID SEARCH ALL INBOX",
        ]
    );
    assert_eq!(
        synced(&env.drain_events()),
        [Synced {
            mailbox: "INBOX".into(),
            uids: vec![4, 3],
            removed: vec![2],
            end_reached: true,
            new_mail: true,
        }]
    );
    assert_eq!(env.repo.uids(&acc(), "INBOX").unwrap(), [1, 3, 4]);

    // Nothing changed: the fallback still checks flags and the UID set, but sends no event.
    env.imap.clear_commands();
    eng.sync_mailbox("INBOX", true).await.unwrap();
    assert_eq!(env.imap.commands().len(), 4);
    assert!(env.drain_events().is_empty());
}

#[tokio::test(start_paused = true)]
async fn qresync_vanished_removes_without_uid_search() {
    let env = env();
    let caps = Capabilities {
        qresync: true,
        ..caps()
    };
    fill(&env, "INBOX", 3);
    let eng = engine_with(&env, caps);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    let modseq = inbox(&env).highestmodseq.unwrap();
    env.drain_events();
    env.imap.clear_commands();

    env.imap.expunge_remote("INBOX", &[2]);
    env.imap.set_flags_remote("INBOX", 1, Flags::FLAGGED);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();

    assert_eq!(r, report(0, 1, 1, false));
    assert_eq!(
        env.imap.commands(),
        [
            "SELECT INBOX".to_owned(),
            format!("UID FETCH INBOX FLAGS CHANGEDSINCE {modseq} VANISHED"),
        ]
    );
    let ev = synced(&env.drain_events());
    assert_eq!(
        (ev[0].uids.clone(), ev[0].removed.clone()),
        (vec![1], vec![2])
    );
    assert_eq!(env.repo.uids(&acc(), "INBOX").unwrap(), [1, 3]);
}

#[tokio::test(start_paused = true)]
async fn uidvalidity_reset_drops_cache_and_resyncs() {
    let env = env();
    fill(&env, "INBOX", 4);
    let eng = engine(&env);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    assert_eq!(env.repo.uids(&acc(), "INBOX").unwrap(), [2, 3, 4]);
    let cp = tailbox_core::IndexCheckpoint {
        lowest_indexed_uid: 2,
        uidvalidity: 1,
    };
    env.repo.set_checkpoint(&acc(), "INBOX", cp).unwrap();
    env.drain_events();
    env.imap.clear_commands();

    assert_eq!(env.imap.bump_uidvalidity("INBOX"), 2);
    let r = eng.sync_mailbox("INBOX", true).await.unwrap();

    assert_eq!(
        r,
        MailboxReport {
            path: "INBOX".into(),
            new: 3,
            changed: 0,
            removed: 3,
            uidvalidity_reset: true,
            needs_backfill: true,
        }
    );
    assert_eq!(
        env.imap.commands(),
        [
            "SELECT INBOX",
            "UID SEARCH ALL INBOX",
            "UID FETCH INBOX 2,3,4 HEADERS"
        ]
    );
    let events = env.drain_events();
    let rows = synced_rows(&events);
    assert!(rows.iter().all(|r| r.id.uidvalidity == 2));
    let Action::HeadersSynced {
        removed, new_mail, ..
    } = &events[0]
    else {
        panic!("expected HeadersSynced");
    };
    assert_eq!(
        removed,
        &[id("INBOX", 1, 2), id("INBOX", 1, 3), id("INBOX", 1, 4)]
    );
    assert!(!new_mail);
    assert_eq!(env.repo.checkpoint(&acc(), "INBOX").unwrap(), None);
    assert_eq!(env.repo.message_count(), 3);
    assert_eq!(inbox(&env).uidvalidity, 2);

    // The old back-fill work was dropped; the new one (UID 1) uses the new UIDVALIDITY.
    assert!(!eng.backfill_step().await.unwrap());
    assert_eq!(
        env.repo.get_messages(&[id("INBOX", 2, 1)]).unwrap().len(),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn wide_new_range_uses_uid_search() {
    let env = env();
    fill(&env, "INBOX", 1);
    let eng = engine(&env);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    env.drain_events();
    env.imap.clear_commands();

    // UIDNEXT jumps by more than NEW_RANGE_MAX; only two of the new messages survive.
    let body = raw(9);
    let added: Vec<u32> = (0..=NEW_RANGE_MAX)
        .map(|_| env.imap.add_message("INBOX", &body, Flags::EMPTY))
        .collect();
    let (gone, kept) = added.split_at(added.len() - 2);
    env.imap.expunge_remote("INBOX", gone);
    env.imap.expunge_remote("INBOX", &[1]); // and the cached one goes too
    let r = eng.sync_mailbox("INBOX", true).await.unwrap();

    assert_eq!((r.new, r.removed), (2, 1));
    let c = env.imap.commands();
    assert_eq!(c[1], "UID SEARCH ALL INBOX");
    assert_eq!(
        c[2],
        format!("UID FETCH INBOX {},{} HEADERS", kept[0], kept[1])
    );
    // The UID list from the search is reused for the expunge check.
    assert_eq!(cmds(&env, "UID SEARCH").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn backfill_fetches_older_headers_until_end_reached() {
    let env = env();
    fill(&env, "INBOX", 7);
    let eng = engine(&env);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    env.drain_events();
    env.imap.clear_commands();

    assert!(eng.backfill_step().await.unwrap());
    assert!(!eng.backfill_step().await.unwrap());
    assert!(!eng.backfill_step().await.unwrap()); // nothing left: no command

    assert_eq!(
        env.imap.commands(),
        ["UID FETCH INBOX 3,4 HEADERS", "UID FETCH INBOX 1,2 HEADERS"]
    );
    assert_eq!(
        synced(&env.drain_events()),
        [
            Synced {
                mailbox: "INBOX".into(),
                uids: vec![4, 3],
                removed: vec![],
                end_reached: false,
                new_mail: false,
            },
            Synced {
                mailbox: "INBOX".into(),
                uids: vec![2, 1],
                removed: vec![],
                end_reached: true,
                new_mail: false,
            },
        ]
    );
    assert_eq!(
        env.repo.uids(&acc(), "INBOX").unwrap(),
        [1, 2, 3, 4, 5, 6, 7]
    );

    // Once complete, an incremental sync reports end_reached.
    fill(&env, "INBOX", 1);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(!r.needs_backfill);
    assert!(synced(&env.drain_events())[0].end_reached);
}

#[tokio::test(start_paused = true)]
async fn backfill_is_relearned_by_a_fresh_engine_and_survives_expunges() {
    let env = env();
    fill(&env, "INBOX", 7);
    engine(&env).sync_mailbox("INBOX", false).await.unwrap();
    env.drain_events();

    // A restarted engine has no back-fill knowledge until the EXISTS check finds the gap.
    let eng = engine(&env);
    assert!(!eng.backfill_step().await.unwrap());
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(r.needs_backfill);
    assert_eq!(cmds(&env, "UID SEARCH").len(), 2);
    // No change but the gap: no event.
    assert!(env.drain_events().is_empty());

    // A pending message expunged remotely makes EXISTS disagree again: the gap is recomputed.
    env.imap.expunge_remote("INBOX", &[4]);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(r.needs_backfill);
    assert_eq!(cmds(&env, "UID SEARCH").len(), 3);
    env.imap.clear_commands();
    assert!(eng.backfill_step().await.unwrap());
    assert_eq!(env.imap.commands(), ["UID FETCH INBOX 2,3 HEADERS"]);

    // A pending message expunged between sync and back-fill is simply not returned.
    env.imap.expunge_remote("INBOX", &[1]);
    assert!(!eng.backfill_step().await.unwrap());
    let ev = synced(&env.drain_events());
    assert!(ev.last().unwrap().uids.is_empty() && ev.last().unwrap().end_reached);
}

#[tokio::test(start_paused = true)]
async fn known_backfill_work_avoids_repeated_uid_search() {
    let env = env();
    fill(&env, "INBOX", 5);
    let eng = engine(&env);
    eng.sync_mailbox("INBOX", false).await.unwrap(); // pending [1, 2]
    assert_eq!(cmds(&env, "UID SEARCH").len(), 1);
    // New mail and a flag change: EXISTS matches cached + new + pending, no UID SEARCH.
    fill(&env, "INBOX", 1);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(r.needs_backfill);
    env.imap.set_flags_remote("INBOX", 5, Flags::SEEN);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(r.needs_backfill && r.changed == 1);
    assert_eq!(cmds(&env, "UID SEARCH").len(), 1);
    // A pending UID expunged remotely: the count mismatch triggers a search.
    env.imap.expunge_remote("INBOX", &[1]);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(r.needs_backfill);
    assert_eq!(cmds(&env, "UID SEARCH").len(), 2);
    env.imap.clear_commands();
    assert!(!eng.backfill_step().await.unwrap());
    assert_eq!(env.imap.commands(), ["UID FETCH INBOX 2 HEADERS"]);
}

#[tokio::test(start_paused = true)]
async fn qresync_vanished_pending_uid_is_dropped_from_backfill() {
    let env = env();
    let caps = Capabilities {
        qresync: true,
        ..caps()
    };
    fill(&env, "INBOX", 5);
    let eng = engine_with(&env, caps);
    eng.sync_mailbox("INBOX", false).await.unwrap(); // pending [1, 2]
    env.imap.expunge_remote("INBOX", &[1]);
    // VANISHED lists 1, which is not cached: EXISTS (4) != 3 + 2 pending, so the gap is
    // recomputed.
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(r.needs_backfill);
    assert_eq!(r.removed, 0);
    env.imap.clear_commands();
    assert!(!eng.backfill_step().await.unwrap());
    assert_eq!(env.imap.commands(), ["UID FETCH INBOX 2 HEADERS"]);
}

#[tokio::test(start_paused = true)]
async fn backfill_failure_keeps_the_work() {
    let env = env();
    fill(&env, "INBOX", 5);
    let (eng, faulty) = faulty_engine(&env, caps());
    eng.sync_mailbox("INBOX", false).await.unwrap();
    faulty.fail("fetch_headers INBOX", PortError::Offline("x".into()));
    assert!(eng.backfill_step().await.is_err());
    assert!(!eng.backfill_step().await.unwrap());
    assert_eq!(env.repo.uids(&acc(), "INBOX").unwrap(), [1, 2, 3, 4, 5]);
}

#[tokio::test(start_paused = true)]
async fn errors_propagate_and_leave_state_untouched() {
    let env = env();
    fill(&env, "INBOX", 2);
    let (eng, faulty) = faulty_engine(&env, caps());

    faulty.fail("select INBOX", PortError::Offline("down".into()));
    assert_eq!(
        eng.sync_mailbox("INBOX", false).await,
        Err(PortError::Offline("down".into()))
    );
    env.repo.fail_next(PortError::Storage("disk".into()));
    assert!(matches!(
        eng.sync_mailbox("INBOX", false).await,
        Err(PortError::Storage(_))
    ));
    faulty.fail("list_uids INBOX", PortError::Transient("busy".into()));
    assert!(eng.sync_mailbox("INBOX", false).await.is_err());
    faulty.fail("fetch_headers INBOX", PortError::Transient("busy".into()));
    assert!(eng.sync_mailbox("INBOX", false).await.is_err());
    // Nothing was stored and no event was sent; a retry is a normal first sync.
    assert!(env.repo.mailboxes(&acc()).unwrap().is_empty());
    assert!(env.drain_events().is_empty());
    assert_eq!(eng.sync_mailbox("INBOX", false).await.unwrap().new, 2);

    // Incremental: a failing CHANGEDSINCE / flag fetch aborts before the state moves.
    fill(&env, "INBOX", 1);
    env.imap.fail_next(PortError::Transient("busy".into())); // the SELECT
    assert!(eng.sync_mailbox("INBOX", false).await.is_err());
    faulty.fail("fetch_headers INBOX", PortError::Transient("busy".into()));
    assert!(eng.sync_mailbox("INBOX", false).await.is_err());
    assert_eq!(inbox(&env).uidnext, 3);
    env.drain_events();
    let r = eng.sync_mailbox("INBOX", true).await.unwrap();
    assert_eq!(r.new, 1);
}

#[tokio::test(start_paused = true)]
async fn first_sync_drops_stale_rows_without_sync_state() {
    let env = env();
    fill(&env, "INBOX", 1);
    // A row from an interrupted earlier first sync, no longer on the server.
    let stale = tailbox_mime::summarize(
        id("INBOX", 1, 99),
        b"Subject: old\r\n\r\n",
        Flags::EMPTY,
        1,
        tailbox_core::Timestamp::default(),
    );
    env.repo.upsert_messages(&[stale]).unwrap();
    let eng = engine(&env);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert_eq!((r.new, r.removed), (1, 1));
    assert_eq!(synced(&env.drain_events())[0].removed, [99]);
    assert_eq!(env.repo.uids(&acc(), "INBOX").unwrap(), [1]);
}

#[tokio::test(start_paused = true)]
async fn backfill_work_that_vanishes_is_forgotten() {
    let env = env();
    fill(&env, "INBOX", 5);
    let eng = engine(&env);
    assert!(
        eng.sync_mailbox("INBOX", false)
            .await
            .unwrap()
            .needs_backfill
    ); // [1, 2]
    env.imap.expunge_remote("INBOX", &[1, 2]);
    let r = eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(!r.needs_backfill);
    assert!(!eng.backfill_step().await.unwrap());
}
