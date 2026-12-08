//! Body fetch through the cache.

use super::*;
use tailbox_core::{Flags, PortError};

#[tokio::test(start_paused = true)]
async fn fetch_body_uses_the_cache_on_second_call() {
    let env = env();
    let uid = env.imap.add_message("INBOX", &raw(1), Flags::EMPTY);
    let eng = engine(&env);
    let mid = id("INBOX", 1, uid);

    let first = eng.fetch_body(&mid).await.unwrap();
    assert_eq!(first.subject, "Message 1");
    assert_eq!(first.text, "Body word1 here.");
    assert_eq!(env.imap.commands(), ["UID FETCH INBOX 1 RFC822"]);
    assert!(env.cache.contains(&mid));

    env.imap.clear_commands();
    let second = eng.fetch_body(&mid).await.unwrap();
    assert_eq!(second, first);
    assert!(env.imap.commands().is_empty());
    assert_eq!(
        env.cache.calls(),
        [
            "get acc/INBOX/1:1",
            "put acc/INBOX/1:1",
            "get acc/INBOX/1:1"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn cache_failures_fall_back_to_imap() {
    let env = env();
    let uid = env.imap.add_message("INBOX", &raw(2), Flags::EMPTY);
    let eng = engine(&env);
    let mid = id("INBOX", 1, uid);
    env.cache.fail_next(PortError::Storage("read".into()));
    env.cache.fail_next(PortError::Storage("write".into()));
    assert_eq!(eng.fetch_body(&mid).await.unwrap().subject, "Message 2");
    assert!(!env.cache.contains(&mid));
    assert_eq!(env.imap.commands().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn fetch_body_errors() {
    let env = env();
    let eng = engine(&env);
    // Missing message: the IMAP error is returned as is.
    assert!(matches!(
        eng.fetch_body(&id("INBOX", 1, 99)).await,
        Err(PortError::NotFound(_))
    ));
    // Unparsable message: permanent.
    let uid = env.imap.add_message("INBOX", b"", Flags::EMPTY);
    assert!(matches!(
        eng.fetch_body(&id("INBOX", 1, uid)).await,
        Err(PortError::Permanent(_))
    ));
}
