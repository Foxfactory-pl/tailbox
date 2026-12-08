//! Ports owned by the sync crate: opening IMAP sessions and IDLE.
//!
//! [`ImapPort`] in `tailbox-core` is one connected, authenticated session. The
//! [`AccountActor`](crate::actor::AccountActor) needs to open sessions (and reopen them after a
//! network failure), and a second, IDLE-only session on INBOX. These two traits describe that.
//! The production implementation is [`crate::imap::TlsImapConnector`]; tests use
//! `testing::FakeConnector` (feature `test-fakes`).

use async_trait::async_trait;
use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;
use tailbox_core::{ImapPort, PortResult};

/// Outcome of one IDLE wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleEvent {
    /// The server reported a change (`EXISTS`, `EXPUNGE`, `FETCH`): sync the mailbox.
    Changed,
    /// The wait ran out without news; the caller re-issues IDLE.
    Timeout,
}

/// A session that sits in IDLE on one mailbox.
#[async_trait]
pub trait IdleSession: Send + Debug {
    /// Enter IDLE, wait for a change or for `max` to elapse, then leave IDLE (`DONE`).
    ///
    /// An error means the connection is unusable; the caller drops the session and reconnects.
    async fn wait(&mut self, max: Duration) -> PortResult<IdleEvent>;
}

/// Opens IMAP sessions for one account.
#[async_trait]
pub trait ImapConnector: Send + Sync + Debug {
    /// Connect, secure (TLS or STARTTLS), authenticate and return a command session.
    async fn connect(&self) -> PortResult<Arc<dyn ImapPort>>;
    /// Like [`ImapConnector::connect`], then `SELECT path` and return a session ready to IDLE.
    async fn connect_idle(&self, path: &str) -> PortResult<Box<dyn IdleSession>>;
}
