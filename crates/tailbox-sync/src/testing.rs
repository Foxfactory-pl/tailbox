//! Fakes for this crate's ports and a ready-made test environment.
//!
//! Compiled for this crate's tests and, for other crates (the GTK app), behind the Cargo
//! feature `test-fakes`. Like the fakes in `tailbox_core::testing` they are deterministic,
//! cheap to clone (clones share state) and free of IO.

use crate::connect::{IdleEvent, IdleSession, ImapConnector};
use crate::context::{AccountContext, EventSink, PauseSwitch};
use crate::settings::SyncSettings;
use crate::time::TokioClock;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;
use tailbox_core::testing::{
    FakeBodyCache, FakeImap, FakeRepository, FakeSearchIndex, FakeSmtp, Probe,
};
use tailbox_core::{
    Account, AccountId, Action, AuthKind, ImapPort, MailboxRole, PortResult, Security, ServerCfg,
    Timestamp,
};
use tokio::sync::Notify;

/// [`ImapConnector`] over a [`FakeImap`]: every `connect` hands out the same fake server.
///
/// Connection attempts go through a [`Probe`] (`fail_next`, `set_offline`, ...) and are logged
/// as `"CONNECT"` and `"CONNECT IDLE <path>"`; each IDLE wait is logged as `"IDLE <path>"`.
/// [`FakeConnector::notify_idle`] wakes one waiting IDLE session with [`IdleEvent::Changed`].
#[derive(Debug, Clone)]
pub struct FakeConnector {
    imap: FakeImap,
    probe: Probe,
    idle_probe: Probe,
    notify: Arc<Notify>,
}

impl FakeConnector {
    /// A connector for `imap`.
    pub fn new(imap: FakeImap) -> Self {
        Self {
            imap,
            probe: Probe::new(),
            idle_probe: Probe::new(),
            notify: Arc::new(Notify::new()),
        }
    }

    /// The fake server.
    pub fn imap(&self) -> &FakeImap {
        &self.imap
    }

    /// Failure injection and log for `connect` / `connect_idle`.
    pub fn probe(&self) -> &Probe {
        &self.probe
    }

    /// Failure injection and log for IDLE waits.
    pub fn idle_probe(&self) -> &Probe {
        &self.idle_probe
    }

    /// Wake one IDLE session (or the next one to wait) with [`IdleEvent::Changed`].
    pub fn notify_idle(&self) {
        self.notify.notify_one();
    }
}

#[async_trait]
impl ImapConnector for FakeConnector {
    async fn connect(&self) -> PortResult<Arc<dyn ImapPort>> {
        self.probe.enter("CONNECT")?;
        Ok(Arc::new(self.imap.clone()))
    }

    async fn connect_idle(&self, path: &str) -> PortResult<Box<dyn IdleSession>> {
        self.probe.enter(format!("CONNECT IDLE {path}"))?;
        Ok(Box::new(FakeIdleSession {
            path: path.to_owned(),
            probe: self.idle_probe.clone(),
            notify: self.notify.clone(),
        }))
    }
}

/// IDLE session handed out by [`FakeConnector::connect_idle`].
#[derive(Debug)]
pub struct FakeIdleSession {
    path: String,
    probe: Probe,
    notify: Arc<Notify>,
}

#[async_trait]
impl IdleSession for FakeIdleSession {
    async fn wait(&mut self, max: Duration) -> PortResult<IdleEvent> {
        self.probe.enter(format!("IDLE {}", self.path))?;
        Ok(
            match crate::time::timeout(max, self.notify.notified()).await {
                Some(()) => IdleEvent::Changed,
                None => IdleEvent::Timeout,
            },
        )
    }
}

/// An account `acc@example.com` with id `"acc"` on `imap.example.com:993` (TLS).
pub fn test_account() -> Account {
    Account {
        id: AccountId::new("acc"),
        display_name: "Test".into(),
        email: "acc@example.com".into(),
        imap: ServerCfg {
            host: "imap.example.com".into(),
            port: 993,
            security: Security::Tls,
        },
        smtp: ServerCfg {
            host: "smtp.example.com".into(),
            port: 465,
            security: Security::Tls,
        },
        auth: AuthKind::Password,
        special_folders: Vec::new(),
    }
}

/// Everything a sync test needs, wired together. Fields are public handles for assertions.
#[derive(Debug)]
pub struct TestEnv {
    /// Fake server (pre-populated with `INBOX`, `Sent`, `Drafts`, `Trash`, `Junk`, `Archive`
    /// carrying SPECIAL-USE roles).
    pub imap: FakeImap,
    /// Connector over `imap`.
    pub connector: FakeConnector,
    /// Fake SMTP server.
    pub smtp: FakeSmtp,
    /// Header cache and op queue; linked to `index`, so deletes and resets unindex too.
    pub repo: FakeRepository,
    /// Search index.
    pub index: FakeSearchIndex,
    /// Body cache.
    pub cache: FakeBodyCache,
    /// Clock following tokio time, starting at 1 700 000 000 s.
    pub clock: TokioClock,
    /// Metered-network switch.
    pub pause: PauseSwitch,
    /// Event sink given to the code under test.
    pub events: EventSink,
    /// Receiving end of `events`.
    pub rx: async_channel::Receiver<Action>,
    /// The account.
    pub account: Account,
    /// Settings (defaults; tweak before calling [`TestEnv::ctx`]).
    pub settings: SyncSettings,
}

impl Default for TestEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl TestEnv {
    /// A fresh environment. Call inside a tokio runtime (the clock reads tokio time).
    pub fn new() -> Self {
        let imap = FakeImap::new();
        for (path, role) in [
            ("INBOX", MailboxRole::Inbox),
            ("Sent", MailboxRole::Sent),
            ("Drafts", MailboxRole::Drafts),
            ("Trash", MailboxRole::Trash),
            ("Junk", MailboxRole::Junk),
            ("Archive", MailboxRole::Archive),
        ] {
            imap.add_mailbox(path, Some(role));
        }
        let (events, rx) = EventSink::channel();
        let index = FakeSearchIndex::new();
        Self {
            connector: FakeConnector::new(imap.clone()),
            imap,
            smtp: FakeSmtp::new(),
            repo: FakeRepository::new().with_index(index.clone()),
            index,
            cache: FakeBodyCache::new(),
            clock: TokioClock::starting_at(Timestamp::from_secs(1_700_000_000)),
            pause: PauseSwitch::new(),
            events,
            rx,
            account: test_account(),
            settings: SyncSettings::default(),
        }
    }

    /// An [`AccountContext`] over the fakes.
    pub fn ctx(&self) -> AccountContext {
        AccountContext {
            account: self.account.clone(),
            repo: Arc::new(self.repo.clone()),
            index: Arc::new(self.index.clone()),
            cache: Arc::new(self.cache.clone()),
            clock: Arc::new(self.clock),
            events: self.events.clone(),
            settings: self.settings.clone(),
            pause: self.pause.gate(),
        }
    }

    /// All events emitted so far (drains the channel).
    pub fn drain_events(&self) -> Vec<Action> {
        std::iter::from_fn(|| self.rx.try_recv().ok()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn connector_logs_and_fails() {
        let env = TestEnv::new();
        let c = env.connector.clone();
        let s = c.connect().await.unwrap();
        assert_eq!(s.select("INBOX").await.unwrap().uidvalidity, 1);
        c.probe().set_offline(true);
        assert!(c.connect().await.is_err());
        assert!(c.connect_idle("INBOX").await.is_err());
        c.probe().clear_failures();
        let mut idle = c.connect_idle("INBOX").await.unwrap();
        assert_eq!(c.probe().calls(), ["CONNECT", "CONNECT IDLE INBOX"]);
        assert_eq!(c.imap().mailbox_paths().len(), 6);

        assert_eq!(
            idle.wait(Duration::from_secs(60)).await.unwrap(),
            IdleEvent::Timeout
        );
        c.notify_idle();
        assert_eq!(
            idle.wait(Duration::from_secs(60)).await.unwrap(),
            IdleEvent::Changed
        );
        c.idle_probe()
            .fail_next(tailbox_core::PortError::Offline("x".into()));
        assert!(idle.wait(Duration::from_secs(1)).await.is_err());
        assert_eq!(c.idle_probe().calls(), ["IDLE INBOX", "IDLE INBOX"]);
    }

    #[tokio::test(start_paused = true)]
    async fn env_wires_fakes() {
        let env = TestEnv::default();
        let ctx = env.ctx();
        assert_eq!(ctx.account.id.as_str(), "acc");
        ctx.events.emit(Action::Refresh);
        assert_eq!(env.drain_events(), vec![Action::Refresh]);
        assert_eq!(env.drain_events(), Vec::<Action>::new());
        assert!(!ctx.pause.is_paused());
        assert!(format!("{ctx:?}").contains("acc"));
        let _ = env.smtp.sent();
    }
}
