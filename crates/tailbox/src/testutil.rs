//! Helpers shared by the unit tests of this crate.

use crate::backend::{
    AccountSetupService, Backend, BackendEvent, Discovered, DiscoverySource, SetupError,
};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use tailbox_core::{
    Account, AccountId, Action, Address, AuthKind, Effect, Flags, MessageId, MessageSummary,
    OAuthProvider, Security, ServerCfg, Timestamp,
};

pub(crate) fn server() -> ServerCfg {
    ServerCfg {
        host: "mail.example".into(),
        port: 993,
        security: Security::Tls,
    }
}

pub(crate) fn account(id: &str, name: &str) -> Account {
    Account {
        id: AccountId::new(id),
        display_name: name.into(),
        email: format!("{id}@example.org"),
        imap: server(),
        smtp: server(),
        auth: AuthKind::Password,
        special_folders: vec![],
    }
}

pub(crate) fn summary(account: &str, uid: u32, secs: i64, subject: &str) -> MessageSummary {
    MessageSummary {
        id: MessageId::new(AccountId::new(account), "INBOX", 1, uid),
        from: Some(Address::named("Ann Lee", "ann@example.com")),
        to: vec![Address::new("me@example.org")],
        subject: subject.into(),
        date: Timestamp::from_secs(secs),
        flags: Flags::EMPTY,
        preview: "Preview text".into(),
        has_attachments: false,
        size: 1000,
        thread_key: String::new(),
    }
}

/// A backend that records effects and answers each with `Action::Refresh`.
#[derive(Debug)]
pub(crate) struct ScriptedBackend {
    received: Mutex<Vec<Effect>>,
    tx: async_channel::Sender<BackendEvent>,
    rx: async_channel::Receiver<BackendEvent>,
}

impl Default for ScriptedBackend {
    fn default() -> Self {
        let (tx, rx) = async_channel::unbounded();
        Self {
            received: Mutex::default(),
            tx,
            rx,
        }
    }
}

impl ScriptedBackend {
    pub(crate) fn received(&self) -> Vec<Effect> {
        self.received.lock().unwrap().clone()
    }
    pub(crate) fn push(&self, e: BackendEvent) {
        self.tx.try_send(e).unwrap();
    }
}

impl Backend for ScriptedBackend {
    fn send(&self, effect: Effect) {
        self.received.lock().unwrap().push(effect);
        self.push(Action::Refresh.into());
    }
    fn events(&self) -> async_channel::Receiver<BackendEvent> {
        self.rx.clone()
    }
    fn setup(&self) -> Arc<dyn AccountSetupService> {
        Arc::new(NullSetup)
    }
}

#[derive(Debug)]
pub(crate) struct NullSetup;

#[async_trait]
impl AccountSetupService for NullSetup {
    async fn discover(&self, _email: &str) -> Result<Discovered, SetupError> {
        Ok(Discovered {
            display_name: "x".into(),
            imap: server(),
            smtp: server(),
            auth: AuthKind::Password,
            source: DiscoverySource::Manual,
        })
    }
    async fn test_password(&self, _a: &Account, _p: &str) -> Result<(), SetupError> {
        Ok(())
    }
    async fn sign_in_oauth(&self, _a: &Account, _p: OAuthProvider) -> Result<(), SetupError> {
        Ok(())
    }
    async fn finish(&self, _a: Account, _p: Option<String>) -> Result<(), SetupError> {
        Ok(())
    }
}
