//! The initial full index and the indexing of arrivals.

use super::*;
use crate::engine::IndexStep;
use tailbox_core::{
    Clock, Flags, IndexCheckpoint, MailRepository, Mailbox, MailboxRole, PortError, SearchIndex,
    parse_query,
};

/// Run index steps until `Done` (at most 50); returns the steps.
async fn run_index(eng: &SyncEngine) -> Vec<IndexStep> {
    let mut steps = Vec::new();
    for _ in 0..50 {
        let s = eng.index_step().await.unwrap();
        steps.push(s);
        if s == IndexStep::Done {
            return steps;
        }
    }
    panic!("index did not finish: {steps:?}");
}

fn hits(env: &TestEnv, q: &str) -> Vec<MessageId> {
    env.index.search(&parse_query(q), 100).unwrap()
}

fn cp(env: &TestEnv, path: &str) -> Option<IndexCheckpoint> {
    env.repo.checkpoint(&acc(), path).unwrap()
}

#[tokio::test(start_paused = true)]
async fn index_fetches_only_text_parts_and_skips_trash_and_junk() {
    let env = env();
    fill(&env, "INBOX", 3);
    fill(&env, "Sent", 1);
    fill(&env, "Trash", 1);
    fill(&env, "Junk", 1);
    let eng = engine(&env);
    eng.sync_folders().await.unwrap();
    env.imap.clear_commands();

    let steps = run_index(&eng).await;

    assert_eq!(
        steps,
        [
            IndexStep::Indexed { done: 2, total: 4 },
            IndexStep::Indexed { done: 3, total: 4 },
            IndexStep::Indexed { done: 4, total: 4 },
            IndexStep::Done,
        ]
    );
    let c = env.imap.commands();
    assert!(!c.iter().any(|c| c.contains("RFC822")), "{c:?}");
    let texts: Vec<String> = c.iter().filter(|c| c.ends_with(" TEXT")).cloned().collect();
    assert_eq!(
        texts,
        [
            "UID FETCH INBOX 3,2 TEXT",
            "UID FETCH INBOX 1 TEXT",
            "UID FETCH Sent 1 TEXT",
        ]
    );
    assert!(!c.iter().any(|c| c.contains("Trash") || c.contains("Junk")));
    assert_eq!(env.index.len(), 4);
    // One event per message (INBOX 3, 2, 1, then Sent 1), then the final one.
    assert_eq!(
        progress(&env.drain_events()),
        [(1, 4), (2, 4), (3, 4), (4, 4), (4, 4)]
    );
    // Done is reported once.
    assert_eq!(eng.index_step().await.unwrap(), IndexStep::Done);
    assert!(env.drain_events().is_empty());

    // Documents carry the header fields and the body text.
    assert_eq!(hits(&env, "from:alice word3"), [id("INBOX", 1, 3)]);
    assert_eq!(hits(&env, "to:carol subject:message word1").len(), 2); // INBOX and Sent
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 1);
}

#[tokio::test(start_paused = true)]
async fn progress_counts_every_message_including_expunged_ones() {
    let env = env();
    fill(&env, "INBOX", 5);
    let (eng, faulty) = faulty_engine(&env, caps());
    eng.sync_folders().await.unwrap();
    env.drain_events();
    faulty.vanish(4);

    // Batch 5, 4: two events, the expunged 4 counts, only 5 is indexed.
    assert_eq!(
        eng.index_step().await.unwrap(),
        IndexStep::Indexed { done: 2, total: 5 }
    );
    assert_eq!(progress(&env.drain_events()), [(1, 5), (2, 5)]);
    assert_eq!(env.index.len(), 1);

    // The next batch continues from the checkpoint; `done` never exceeds `total`.
    assert_eq!(
        eng.index_step().await.unwrap(),
        IndexStep::Indexed { done: 4, total: 5 }
    );
    assert_eq!(progress(&env.drain_events()), [(3, 5), (4, 5)]);
    assert_eq!(
        eng.index_step().await.unwrap(),
        IndexStep::Indexed { done: 5, total: 5 }
    );
    assert_eq!(progress(&env.drain_events()), [(5, 5)]);

    // A failing fetch emits nothing: the whole batch is redone later.
    let env = super::env();
    fill(&env, "INBOX", 3);
    let (eng, faulty) = faulty_engine(&env, caps());
    eng.sync_folders().await.unwrap();
    env.drain_events();
    faulty.fail("text INBOX", PortError::Transient("x".into()));
    assert!(eng.index_step().await.is_err());
    assert!(progress(&env.drain_events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn index_uses_cached_headers_and_throttles() {
    let env = env();
    fill(&env, "INBOX", 3);
    let eng = engine(&env);
    eng.sync_all(false).await.unwrap();
    env.imap.clear_commands();
    let t0 = env.clock.now();

    let steps = run_index(&eng).await;

    assert_eq!(steps.len(), 3);
    assert!(
        cmds(&env, "UID FETCH INBOX")
            .iter()
            .all(|c| c.ends_with("TEXT"))
    );
    assert!(!env.imap.commands().iter().any(|c| c.contains("HEADERS")));
    // Two batches, each followed by the 50 ms throttle.
    assert_eq!(env.clock.now().as_millis() - t0.as_millis(), 100);
    // Folders known from header sync are not selected again for the total.
    // INBOX twice, then Archive, Drafts and Sent once to start (and finish) them.
    assert_eq!(cmds(&env, "SELECT").len(), 2 + 3);
}

#[tokio::test(start_paused = true)]
async fn trash_and_junk_are_indexed_when_enabled() {
    let mut env = env();
    env.settings.index_trash = true;
    env.settings.index_spam = true;
    fill(&env, "Trash", 1);
    fill(&env, "Junk", 1);
    let eng = engine(&env);
    eng.sync_folders().await.unwrap();
    run_index(&eng).await;
    assert!(env.index.contains(&id("Trash", 1, 1)));
    assert!(env.index.contains(&id("Junk", 1, 1)));
}

#[tokio::test(start_paused = true)]
async fn paused_index_sends_nothing() {
    let env = env();
    fill(&env, "INBOX", 1);
    let eng = engine(&env);
    eng.sync_folders().await.unwrap();
    env.imap.clear_commands();
    env.pause.set_paused(true);

    assert_eq!(eng.index_step().await.unwrap(), IndexStep::Paused);
    assert!(env.imap.commands().is_empty());
    assert!(env.drain_events().is_empty());

    env.pause.set_paused(false);
    run_index(&eng).await;
    assert_eq!(env.index.len(), 1);
    // Finished folders need no IMAP: a paused gate then still reports Done.
    env.pause.set_paused(true);
    env.imap.clear_commands();
    assert_eq!(eng.index_step().await.unwrap(), IndexStep::Done);
    assert!(env.imap.commands().is_empty());
}

#[tokio::test(start_paused = true)]
async fn interrupted_index_resumes_from_checkpoint() {
    let env = env();
    fill(&env, "INBOX", 5);
    let eng = engine(&env);
    eng.sync_folders().await.unwrap();
    assert_eq!(
        eng.index_step().await.unwrap(),
        IndexStep::Indexed { done: 2, total: 5 }
    );
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 4);

    // The next step fails (connection lost): the checkpoint stays.
    env.imap.fail_next(PortError::Offline("lost".into()));
    assert!(matches!(eng.index_step().await, Err(PortError::Offline(_))));
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 4);
    drop(eng);

    // A restarted engine over the same repository continues below the checkpoint.
    let eng = engine(&env);
    run_index(&eng).await;
    // The restarted run fetches 3,2 and 1; 5 and 4 were done before the interruption.
    let texts: Vec<String> = cmds(&env, "UID FETCH INBOX")
        .into_iter()
        .filter(|c| c.ends_with("TEXT"))
        .collect();
    assert_eq!(
        texts,
        [
            "UID FETCH INBOX 5,4 TEXT",
            "UID FETCH INBOX 3,2 TEXT",
            "UID FETCH INBOX 1 TEXT"
        ]
    );
    for uid in 1..=5 {
        assert!(env.index.contains(&id("INBOX", 1, uid)));
    }
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 1);
}

#[tokio::test(start_paused = true)]
async fn failure_mid_batch_keeps_checkpoint_and_expunged_messages_are_skipped() {
    let env = env();
    fill(&env, "INBOX", 5);
    let (eng, faulty) = faulty_engine(&env, caps());
    eng.sync_folders().await.unwrap();
    eng.index_step().await.unwrap(); // 5, 4

    faulty.fail("text INBOX", PortError::Transient("x".into()));
    assert!(eng.index_step().await.is_err());
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 4);
    assert!(!env.index.contains(&id("INBOX", 1, 3)));

    // An index write failure also leaves the checkpoint alone.
    env.index.fail_next(PortError::Storage("disk".into()));
    assert!(eng.index_step().await.is_err());
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 4);

    // A message expunged meanwhile is skipped and the checkpoint moves on.
    faulty.vanish(3);
    assert!(matches!(
        eng.index_step().await.unwrap(),
        IndexStep::Indexed { .. }
    ));
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 2);
    assert!(!env.index.contains(&id("INBOX", 1, 3)));
    assert!(env.index.contains(&id("INBOX", 1, 2)));

    // Every message of a batch gone: nothing to index, the folder still finishes.
    faulty.vanish(1);
    eng.index_step().await.unwrap();
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 1);

    // Other IMAP failures of a step propagate too.
    let env = super::env();
    fill(&env, "INBOX", 1);
    let (eng, faulty) = faulty_engine(&env, caps());
    eng.sync_folders().await.unwrap();
    faulty.fail("list_uids INBOX", PortError::Offline("x".into()));
    assert!(eng.index_step().await.is_err());
    // The total is computed before the batch is fetched: nothing is fetched or moved.
    env.imap.clear_commands();
    faulty.fail("select Archive", PortError::Offline("x".into()));
    assert!(eng.index_step().await.is_err());
    assert!(cmds(&env, "UID FETCH INBOX").is_empty());
    faulty.fail("fetch_headers INBOX", PortError::Offline("x".into()));
    assert!(eng.index_step().await.is_err());
    assert_eq!(env.index.len(), 0);
    // A repository failure after the batch was indexed leaves the checkpoint for a retry.
    env.repo.fail_next(PortError::Storage("x".into()));
    assert!(eng.index_step().await.is_err());
    run_index(&eng).await;
    assert_eq!(env.index.len(), 1);
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 1);
}

#[tokio::test(start_paused = true)]
async fn folder_gone_from_server_is_skipped() {
    let env = env();
    fill(&env, "INBOX", 1);
    fill(&env, "Sent", 1);
    let (eng, faulty) = faulty_engine(&env, caps());
    eng.sync_folders().await.unwrap();
    // Archive vanishes while the total is computed, Sent when it is its turn.
    faulty.fail("select Archive", PortError::NotFound("Archive".into()));
    faulty.fail("select Sent", PortError::NotFound("Sent".into()));
    let steps = run_index(&eng).await;
    assert_eq!(steps[0], IndexStep::Indexed { done: 1, total: 1 });
    assert_eq!(steps.last(), Some(&IndexStep::Done));
    assert!(!env.index.contains(&id("Sent", 1, 1)));
    assert_eq!(cmds(&env, "SELECT Archive").len(), 0);
}

#[tokio::test(start_paused = true)]
async fn gmail_indexes_only_all_mail_deduplicated_by_msgid() {
    let env = env();
    let caps = Capabilities {
        gmail: true,
        ..caps()
    };
    env.imap
        .add_mailbox("[Gmail]/All Mail", Some(MailboxRole::Archive));
    fill(&env, "INBOX", 2);
    fill(&env, "[Gmail]/All Mail", 5);
    // UID 2 and 4 carry the same X-GM-MSGID (in different batches), and so do 1 and 5
    // (the last batch is then a duplicate only).
    env.imap.set_gmail_msgid("[Gmail]/All Mail", 4, 777);
    env.imap.set_gmail_msgid("[Gmail]/All Mail", 2, 777);
    env.imap.set_gmail_msgid("[Gmail]/All Mail", 5, 555);
    env.imap.set_gmail_msgid("[Gmail]/All Mail", 1, 555);
    let eng = engine_with(&env, caps);
    eng.sync_folders().await.unwrap();
    env.imap.clear_commands();

    run_index(&eng).await;

    let texts: Vec<String> = env
        .imap
        .commands()
        .into_iter()
        .filter(|c| c.ends_with("TEXT"))
        .collect();
    assert_eq!(
        texts,
        [
            "UID FETCH [Gmail]/All Mail 5,4 TEXT",
            "UID FETCH [Gmail]/All Mail 3 TEXT",
        ]
    );
    assert_eq!(
        cmds(&env, "UID FETCH [Gmail]/All Mail 5,4 X-GM-MSGID").len(),
        1
    );
    assert!(
        !env.imap
            .commands()
            .iter()
            .any(|c| c.contains("INBOX") || c.contains("SELECT Archive"))
    );
    assert_eq!(env.index.len(), 3);
    assert_eq!(
        cmds(&env, "UID FETCH [Gmail]/All Mail 1 X-GM-MSGID").len(),
        1
    );
    // One event per message of every batch (also the ones skipped as duplicates), then the
    // final one.
    assert_eq!(
        progress(&env.drain_events()),
        [(1, 5), (2, 5), (3, 5), (4, 5), (5, 5), (5, 5)]
    );

    // A failing X-GM-MSGID fetch aborts the step.
    let env = super::env();
    env.imap
        .add_mailbox("[Gmail]/All Mail", Some(MailboxRole::Archive));
    fill(&env, "[Gmail]/All Mail", 1);
    let (eng, faulty) = faulty_engine(&env, caps);
    eng.sync_folders().await.unwrap();
    faulty.fail("msgid [Gmail]/All Mail", PortError::Transient("x".into()));
    assert!(eng.index_step().await.is_err());
}

#[test]
fn eligible_folders() {
    let mb = |path: &str, role| Mailbox::new(acc(), path, role);
    let env = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    env.block_on(async {
        let env = super::env();
        let gmail = engine_with(
            &env,
            Capabilities {
                gmail: true,
                ..caps()
            },
        );
        let paths = |v: Vec<Mailbox>| v.into_iter().map(|m| m.path).collect::<Vec<_>>();
        let list = [
            mb("Archive", MailboxRole::Archive),
            mb("[Google Mail]/All Mail", MailboxRole::Archive),
            mb("INBOX", MailboxRole::Inbox),
        ];
        assert_eq!(paths(gmail.eligible(&list)), ["[Google Mail]/All Mail"]);
        assert_eq!(paths(gmail.eligible(&list[..1])), ["Archive"]);
        let other = [
            mb("INBOX", MailboxRole::Inbox),
            mb("[Gmail]/All Mail", MailboxRole::Other),
        ];
        assert_eq!(paths(gmail.eligible(&other)), ["[Gmail]/All Mail"]);
        assert!(gmail.eligible(&other[..1]).is_empty());

        let plain = engine(&env);
        let list = [
            mb("A", MailboxRole::Other),
            mb("Junk", MailboxRole::Junk),
            mb("Trash", MailboxRole::Trash),
            mb("Z", MailboxRole::Inbox),
        ];
        assert_eq!(paths(plain.eligible(&list)), ["Z", "A"]);
    });
}

#[tokio::test(start_paused = true)]
async fn header_sync_indexes_arrivals_after_the_initial_index() {
    let env = env();
    fill(&env, "INBOX", 2);
    fill(&env, "Trash", 1);
    let eng = engine(&env);
    eng.sync_all(false).await.unwrap();
    // Arrivals before the index started are not indexed by header sync.
    fill(&env, "INBOX", 1);
    eng.sync_mailbox("INBOX", true).await.unwrap();
    assert!(cmds(&env, "UID FETCH INBOX 3 TEXT").is_empty());
    assert!(
        env.drain_events()
            .iter()
            .all(|a| !matches!(a, Action::IndexProgress { .. }))
    );

    run_index(&eng).await;
    assert_eq!(env.index.len(), 3);
    env.imap.clear_commands();

    fill(&env, "INBOX", 1);
    fill(&env, "Trash", 1);
    eng.sync_all(true).await.unwrap();
    assert_eq!(cmds(&env, "UID FETCH INBOX 4 TEXT").len(), 1);
    assert!(env.index.contains(&id("INBOX", 1, 4)));
    // Trash is not eligible.
    assert!(
        cmds(&env, "UID FETCH Trash")
            .iter()
            .all(|c| !c.ends_with("TEXT"))
    );

    // An arrival expunged before its text is fetched is skipped.
    let (eng, faulty) = faulty_engine(&env, caps());
    fill(&env, "INBOX", 1);
    faulty.vanish(5);
    env.drain_events();
    eng.sync_mailbox("INBOX", true).await.unwrap();
    // Arrivals never report index progress.
    assert!(
        env.drain_events()
            .iter()
            .all(|a| !matches!(a, Action::IndexProgress { .. }))
    );
    assert!(!env.index.contains(&id("INBOX", 1, 5)));
    // ... while other failures abort the sync before the folder state moves.
    fill(&env, "INBOX", 1);
    faulty.fail("text INBOX", PortError::Offline("x".into()));
    assert!(eng.sync_mailbox("INBOX", true).await.is_err());
    eng.sync_mailbox("INBOX", true).await.unwrap();
    assert!(env.index.contains(&id("INBOX", 1, 6)));
}

#[tokio::test(start_paused = true)]
async fn backfilled_rows_at_or_above_the_checkpoint_are_indexed() {
    let env = env();
    fill(&env, "INBOX", 5);
    let eng = engine(&env);
    // The index starts before any header sync: checkpoint at UIDNEXT 6, then 5, 4 indexed.
    eng.sync_folders().await.unwrap();
    eng.index_step().await.unwrap();
    // Header sync of 5 messages: first screen 3..5 (no new arrivals to index: none >= 6).
    eng.sync_mailbox("INBOX", false).await.unwrap();
    env.imap.clear_commands();
    // Back-fill of 1, 2: below the checkpoint (4), so left to the initial index.
    eng.backfill_step().await.unwrap();
    assert!(!env.imap.commands().iter().any(|c| c.ends_with("TEXT")));
}

#[tokio::test(start_paused = true)]
async fn uidvalidity_change_restarts_the_index() {
    let env = env();
    fill(&env, "INBOX", 4);
    let eng = engine(&env);
    eng.sync_all(false).await.unwrap();
    eng.index_step().await.unwrap(); // 4, 3
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 3);
    env.drain_events();

    env.imap.bump_uidvalidity("INBOX");
    // The index notices the new UIDVALIDITY, lets header sync reset the folder, and restarts.
    let step = eng.index_step().await.unwrap();
    assert_eq!(step, IndexStep::Indexed { done: 2, total: 4 });
    let ev = synced(&env.drain_events());
    assert_eq!(ev[0].removed.len(), 3);
    assert_eq!(cp(&env, "INBOX").unwrap().uidvalidity, 2);
    run_index(&eng).await;
    for uid in 1..=4 {
        assert!(env.index.contains(&id("INBOX", 2, uid)));
    }

    // A (finished) checkpoint of another UIDVALIDITY than the header-synced folder's is
    // stale and replaced by a fresh one.
    let env = super::env();
    fill(&env, "INBOX", 1);
    let eng = engine(&env);
    eng.sync_folders().await.unwrap();
    eng.sync_mailbox("INBOX", false).await.unwrap();
    env.repo
        .set_checkpoint(
            &acc(),
            "INBOX",
            IndexCheckpoint {
                lowest_indexed_uid: 1,
                uidvalidity: 9,
            },
        )
        .unwrap();
    run_index(&eng).await;
    assert!(env.index.contains(&id("INBOX", 1, 1)));
    // Header sync then indexes nothing for a checkpoint of another UIDVALIDITY.
    env.repo
        .set_checkpoint(
            &acc(),
            "INBOX",
            IndexCheckpoint {
                lowest_indexed_uid: 1,
                uidvalidity: 9,
            },
        )
        .unwrap();
    fill(&env, "INBOX", 1);
    eng.sync_mailbox("INBOX", false).await.unwrap();
    assert!(!env.index.contains(&id("INBOX", 1, 2)));
}

#[tokio::test(start_paused = true)]
async fn done_without_known_counts_reports_zero_total() {
    let env = env();
    let eng = engine(&env);
    // No folders at all: done at once.
    assert_eq!(eng.index_step().await.unwrap(), IndexStep::Done);
    assert_eq!(progress(&env.drain_events()), [(0, 0)]);
    let _ = Flags::EMPTY;
}

#[tokio::test(start_paused = true)]
async fn messages_expunged_below_the_checkpoint_finish_the_folder() {
    let env = env();
    fill(&env, "INBOX", 5);
    let eng = engine(&env);
    eng.sync_folders().await.unwrap();
    eng.index_step().await.unwrap(); // 5, 4
    env.imap.expunge_remote("INBOX", &[1, 2, 3]);
    env.imap.clear_commands();
    // Nothing left below the checkpoint: the folder is finished without a TEXT fetch.
    run_index(&eng).await;
    assert!(!env.imap.commands().iter().any(|c| c.ends_with("TEXT")));
    assert_eq!(cp(&env, "INBOX").unwrap().lowest_indexed_uid, 1);
}

#[tokio::test(start_paused = true)]
async fn folder_gone_when_its_turn_comes_is_skipped() {
    let env = env();
    fill(&env, "INBOX", 1);
    fill(&env, "Sent", 1);
    let (eng, faulty) = faulty_engine(&env, caps());
    eng.sync_folders().await.unwrap();
    faulty.fail("select INBOX", PortError::NotFound("INBOX".into()));
    assert_eq!(
        eng.index_step().await.unwrap(),
        IndexStep::Indexed { done: 1, total: 1 }
    );
    assert!(env.index.contains(&id("Sent", 1, 1)));
    // The skipped folder is not retried by this engine.
    run_index(&eng).await;
    assert!(!env.index.contains(&id("INBOX", 1, 1)));
}
