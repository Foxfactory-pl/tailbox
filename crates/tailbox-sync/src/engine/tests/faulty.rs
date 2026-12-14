//! An [`ImapPort`] wrapper that fails chosen calls of a [`FakeImap`] once, by key.

use super::{SyncEngine, TestEnv};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use tailbox_core::testing::FakeImap;
use tailbox_core::{
    Capabilities, Flags, ImapPort, MailboxChanges, MailboxStatus, PortError, PortResult,
    RemoteHeader, RemoteMailbox,
};

/// Keys: `"select <path>"`, `"list_uids <path>"`, `"fetch_headers <path>"`,
/// `"text <path>"`, `"msgid <path>"`, `"raw <path> <uid>"`. Unmatched calls are
/// delegated (and logged by the fake as usual).
#[derive(Debug, Clone)]
pub(crate) struct Faulty {
    inner: FakeImap,
    rules: Arc<Mutex<Vec<(String, PortError)>>>,
    vanished: Arc<Mutex<Vec<u32>>>,
}

impl Faulty {
    /// Fail the next call matching `key` with `err`.
    pub(crate) fn fail(&self, key: &str, err: PortError) {
        self.rules.lock().unwrap().push((key.to_owned(), err));
    }

    /// Leave `uid` out of every text-part answer, as if it was expunged after `list_uids`.
    pub(crate) fn vanish(&self, uid: u32) {
        self.vanished.lock().unwrap().push(uid);
    }

    fn check(&self, key: &str) -> PortResult<()> {
        let mut rules = self.rules.lock().unwrap();
        match rules.iter().position(|(k, _)| *k == key) {
            Some(i) => Err(rules.remove(i).1),
            None => Ok(()),
        }
    }
}

/// An engine over a [`Faulty`] wrapper of the environment's fake server.
pub(crate) fn faulty_engine(env: &TestEnv, caps: Capabilities) -> (SyncEngine, Faulty) {
    env.imap.set_capabilities(caps);
    let f = Faulty {
        inner: env.imap.clone(),
        rules: Arc::default(),
        vanished: Arc::default(),
    };
    (SyncEngine::new(env.ctx(), Arc::new(f.clone()), caps), f)
}

#[async_trait]
impl ImapPort for Faulty {
    async fn capabilities(&self) -> PortResult<Capabilities> {
        self.inner.capabilities().await
    }
    async fn list_mailboxes(&self) -> PortResult<Vec<RemoteMailbox>> {
        self.inner.list_mailboxes().await
    }
    async fn select(&self, path: &str) -> PortResult<MailboxStatus> {
        self.check(&format!("select {path}"))?;
        self.inner.select(path).await
    }
    async fn list_uids(&self, path: &str) -> PortResult<Vec<u32>> {
        self.check(&format!("list_uids {path}"))?;
        self.inner.list_uids(path).await
    }
    async fn fetch_headers(&self, path: &str, uids: &[u32]) -> PortResult<Vec<RemoteHeader>> {
        self.check(&format!("fetch_headers {path}"))?;
        self.inner.fetch_headers(path, uids).await
    }
    async fn fetch_flags_since(&self, path: &str, modseq: u64) -> PortResult<Vec<(u32, Flags)>> {
        self.inner.fetch_flags_since(path, modseq).await
    }
    async fn fetch_raw(&self, path: &str, uid: u32) -> PortResult<Vec<u8>> {
        self.check(&format!("raw {path} {uid}"))?;
        self.inner.fetch_raw(path, uid).await
    }
    async fn fetch_text_parts(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Vec<u8>)>> {
        self.check(&format!("text {path}"))?;
        let mut out = self.inner.fetch_text_parts(path, uids).await?;
        let gone = self.vanished.lock().unwrap();
        out.retain(|(u, _)| !gone.contains(u));
        Ok(out)
    }
    async fn store_flags(
        &self,
        path: &str,
        uids: &[u32],
        add: Flags,
        remove: Flags,
    ) -> PortResult<()> {
        self.inner.store_flags(path, uids, add, remove).await
    }
    async fn move_messages(&self, path: &str, uids: &[u32], dest: &str) -> PortResult<()> {
        self.inner.move_messages(path, uids, dest).await
    }
    async fn expunge(&self, path: &str, uids: &[u32]) -> PortResult<()> {
        self.inner.expunge(path, uids).await
    }
    async fn append(&self, path: &str, flags: Flags, raw: &[u8]) -> PortResult<Option<u32>> {
        self.inner.append(path, flags, raw).await
    }
    async fn fetch_flags(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, Flags)>> {
        self.inner.fetch_flags(path, uids).await
    }
    async fn fetch_changes_since(&self, path: &str, modseq: u64) -> PortResult<MailboxChanges> {
        self.inner.fetch_changes_since(path, modseq).await
    }
    async fn gmail_message_ids(&self, path: &str, uids: &[u32]) -> PortResult<Vec<(u32, u64)>> {
        self.check(&format!("msgid {path}"))?;
        self.inner.gmail_message_ids(path, uids).await
    }
}
