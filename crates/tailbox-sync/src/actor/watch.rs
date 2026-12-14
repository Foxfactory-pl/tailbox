//! An [`ImapPort`] decorator that remembers the first connection-level failure.
//!
//! The op executor and the outbox classify and swallow their IMAP errors (they reschedule the
//! item and emit `OpFailed`), so the actor cannot see from their return values that the
//! command session died. Every session the actor hands out is wrapped in [`Watched`]; after
//! each piece of work the actor calls [`Watched::take_fault`] and reconnects when a
//! retryable or authentication error went through the session.

use async_trait::async_trait;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use tailbox_core::{
    Capabilities, Flags, ImapPort, MailboxChanges, MailboxStatus, PortError, PortResult,
    RemoteHeader, RemoteMailbox,
};

/// True for errors after which the session is not trusted any more: `Offline`, `Transient`
/// (both [`PortError::is_retryable`]) and `Auth` (the adapter invalidated the credentials;
/// a fresh connection fetches new ones).
pub(super) fn needs_reconnect(e: &PortError) -> bool {
    e.is_retryable() || matches!(e, PortError::Auth(_))
}

/// A session plus the first error that calls for a reconnect.
pub(super) struct Watched {
    inner: Arc<dyn ImapPort>,
    fault: Mutex<Option<PortError>>,
}

impl fmt::Debug for Watched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Watched")
            .field("fault", &self.fault)
            .finish_non_exhaustive()
    }
}

impl Watched {
    pub(super) fn new(inner: Arc<dyn ImapPort>) -> Self {
        Self {
            inner,
            fault: Mutex::new(None),
        }
    }

    /// The first reconnect-worthy error seen since the last call, if any.
    pub(super) fn take_fault(&self) -> Option<PortError> {
        self.fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn watch<T>(&self, r: PortResult<T>) -> PortResult<T> {
        if let Err(e) = &r {
            if needs_reconnect(e) {
                self.fault
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert_with(|| e.clone());
            }
        }
        r
    }
}

#[async_trait]
impl ImapPort for Watched {
    async fn capabilities(&self) -> PortResult<Capabilities> {
        self.watch(self.inner.capabilities().await)
    }

    async fn list_mailboxes(&self) -> PortResult<Vec<RemoteMailbox>> {
        self.watch(self.inner.list_mailboxes().await)
    }

    async fn select(&self, path: &str) -> PortResult<MailboxStatus> {
        self.watch(self.inner.select(path).await)
    }

    async fn list_uids(&self, path: &str) -> PortResult<Vec<u32>> {
        self.watch(self.inner.list_uids(path).await)
    }

    async fn fetch_headers(&self, path: &str, uids: &[u32]) -> PortResult<Vec<RemoteHeader>> {
        self.watch(self.inner.fetch_headers(path, uids).await)
    }

    async fn fetch_flags_since(&self, path: &str, modseq: u64) -> PortResult<Vec<(u32, Flags)>> {
        self.watch(self.inner.fetch_flags_since(path, modseq).await)
    }

    async fn fetch_raw(&self, path: &str, uid: u32) -> PortResult<Vec<u8>> {
        self.watch(self.inner.fetch_raw(path, uid).await)
    }

    async fn fetch_text_parts(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Vec<u8>)>> {
        self.watch(self.inner.fetch_text_parts(path, uids).await)
    }

    async fn store_flags(
        &self,
        path: &str,
        uids: &[u32],
        add: Flags,
        remove: Flags,
    ) -> PortResult<()> {
        self.watch(self.inner.store_flags(path, uids, add, remove).await)
    }

    async fn move_messages(&self, path: &str, uids: &[u32], dest: &str) -> PortResult<()> {
        self.watch(self.inner.move_messages(path, uids, dest).await)
    }

    async fn expunge(&self, path: &str, uids: &[u32]) -> PortResult<()> {
        self.watch(self.inner.expunge(path, uids).await)
    }

    async fn append(&self, path: &str, flags: Flags, raw: &[u8]) -> PortResult<Option<u32>> {
        self.watch(self.inner.append(path, flags, raw).await)
    }

    async fn fetch_flags(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Flags)>> {
        self.watch(self.inner.fetch_flags(path, uids).await)
    }

    async fn fetch_changes_since(&self, path: &str, modseq: u64) -> PortResult<MailboxChanges> {
        self.watch(self.inner.fetch_changes_since(path, modseq).await)
    }

    async fn gmail_message_ids(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, u64)>> {
        self.watch(self.inner.gmail_message_ids(path, uids).await)
    }

    async fn gmail_remove_labels(
        &self,
        path: &str,
        uids: &[u32],
        labels: &[String],
    ) -> PortResult<()> {
        self.watch(self.inner.gmail_remove_labels(path, uids, labels).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::MailboxRole;
    use tailbox_core::testing::FakeImap;

    #[tokio::test]
    async fn delegates_every_call_and_records_the_first_fault() {
        let imap = FakeImap::new();
        imap.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        imap.add_mailbox("Trash", Some(MailboxRole::Trash));
        let uid = imap.add_message("INBOX", b"Subject: a\r\n\r\nx", Flags::EMPTY);
        let w = Watched::new(Arc::new(imap.clone()));
        assert!(format!("{w:?}").contains("Watched"));
        assert!(w.capabilities().await.unwrap().idle);
        assert_eq!(w.list_mailboxes().await.unwrap().len(), 2);
        assert_eq!(w.select("INBOX").await.unwrap().exists, 1);
        assert_eq!(w.list_uids("INBOX").await.unwrap(), vec![uid]);
        assert_eq!(w.fetch_headers("INBOX", &[uid]).await.unwrap().len(), 1);
        assert_eq!(w.fetch_flags_since("INBOX", 0).await.unwrap().len(), 1);
        assert_eq!(
            w.fetch_raw("INBOX", uid).await.unwrap(),
            b"Subject: a\r\n\r\nx"
        );
        assert_eq!(
            w.fetch_text_parts("INBOX", &[uid]).await.unwrap()[0]
                .1
                .len(),
            15
        );
        w.store_flags("INBOX", &[uid], Flags::SEEN, Flags::EMPTY)
            .await
            .unwrap();
        assert_eq!(w.fetch_flags("INBOX", &[uid]).await.unwrap().len(), 1);
        assert_eq!(
            w.fetch_changes_since("INBOX", 0).await.unwrap().flags.len(),
            1
        );
        assert_eq!(w.append("INBOX", Flags::SEEN, b"x").await.unwrap(), Some(2));
        w.expunge("INBOX", &[2]).await.unwrap();
        w.move_messages("INBOX", &[uid], "Trash").await.unwrap();
        // Permanent errors (unsupported extension) are not faults.
        assert!(w.gmail_message_ids("INBOX", &[1]).await.is_err());
        assert!(w.gmail_remove_labels("INBOX", &[1], &[]).await.is_err());
        assert_eq!(w.take_fault(), None);

        imap.fail_next(PortError::Transient("busy".into()));
        imap.fail_next(PortError::Auth("bad".into()));
        assert!(w.select("INBOX").await.is_err());
        assert!(w.select("INBOX").await.is_err());
        assert_eq!(w.take_fault(), Some(PortError::Transient("busy".into())));
        assert_eq!(w.take_fault(), None);
    }

    #[test]
    fn reconnect_classification() {
        assert!(needs_reconnect(&PortError::Offline("x".into())));
        assert!(needs_reconnect(&PortError::Auth("x".into())));
        assert!(!needs_reconnect(&PortError::NotFound("x".into())));
        assert!(!needs_reconnect(&PortError::Storage("x".into())));
    }
}
