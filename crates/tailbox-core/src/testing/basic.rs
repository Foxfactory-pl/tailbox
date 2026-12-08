//! Fakes for the clock, secret store, auth provider and browser launcher.

use super::{Probe, lock, probe_api};
use crate::{
    AuthProvider, BrowserLauncher, Clock, Credentials, PortResult, Secret, SecretKey, SecretStore,
    Timestamp,
};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A [`Clock`] that only moves when told to. Clones share the same time.
#[derive(Debug, Clone, Default)]
pub struct FakeClock {
    now: Arc<Mutex<Timestamp>>,
}

impl FakeClock {
    /// A clock at the epoch.
    pub fn new() -> Self {
        Self::default()
    }
    /// A clock at `ts`.
    pub fn at(ts: Timestamp) -> Self {
        Self {
            now: Arc::new(Mutex::new(ts)),
        }
    }
    /// Jump to `ts` (may go backwards).
    pub fn set(&self, ts: Timestamp) {
        *lock(&self.now) = ts;
    }
    /// Move forward by `ms` milliseconds.
    pub fn advance(&self, ms: i64) {
        let mut g = lock(&self.now);
        *g = g.plus_millis(ms);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        *lock(&self.now)
    }
}

/// In-memory [`SecretStore`].
#[derive(Debug, Clone, Default)]
pub struct FakeSecretStore {
    secrets: Arc<Mutex<HashMap<SecretKey, Secret>>>,
    probe: Probe,
}

impl FakeSecretStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }
    /// Put a secret directly, bypassing failure injection and call recording.
    pub fn insert(&self, key: SecretKey, value: Secret) {
        lock(&self.secrets).insert(key, value);
    }
    /// Read a secret directly, bypassing failure injection and call recording.
    pub fn peek(&self, key: &SecretKey) -> Option<Secret> {
        lock(&self.secrets).get(key).cloned()
    }
    /// Number of stored secrets.
    pub fn len(&self) -> usize {
        lock(&self.secrets).len()
    }
    /// True when no secret is stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    probe_api!();
}

#[async_trait]
impl SecretStore for FakeSecretStore {
    async fn get(&self, key: &SecretKey) -> PortResult<Option<Secret>> {
        self.probe
            .enter(format!("get {}/{:?}", key.account, key.kind))?;
        Ok(self.peek(key))
    }
    async fn set(&self, key: &SecretKey, value: Secret) -> PortResult<()> {
        self.probe
            .enter(format!("set {}/{:?}", key.account, key.kind))?;
        self.insert(key.clone(), value);
        Ok(())
    }
    async fn delete(&self, key: &SecretKey) -> PortResult<()> {
        self.probe
            .enter(format!("delete {}/{:?}", key.account, key.kind))?;
        lock(&self.secrets).remove(key);
        Ok(())
    }
}

#[derive(Debug)]
struct AuthState {
    credentials: Credentials,
    invalidations: usize,
}

/// [`AuthProvider`] returning configured credentials.
///
/// `credentials` calls are recorded as `"credentials"`, `invalidate` calls as
/// `"invalidate"` (never failing) and counted by [`FakeAuthProvider::invalidate_count`].
#[derive(Debug, Clone)]
pub struct FakeAuthProvider {
    state: Arc<Mutex<AuthState>>,
    probe: Probe,
}

impl Default for FakeAuthProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeAuthProvider {
    /// Provider returning user `user` with password `password`.
    pub fn new() -> Self {
        Self::with_credentials(Credentials::Password {
            user: "user".into(),
            password: Secret::new("password"),
        })
    }
    /// Provider returning `credentials`.
    pub fn with_credentials(credentials: Credentials) -> Self {
        Self {
            state: Arc::new(Mutex::new(AuthState {
                credentials,
                invalidations: 0,
            })),
            probe: Probe::new(),
        }
    }
    /// Replace the credentials handed out from now on.
    pub fn set_credentials(&self, credentials: Credentials) {
        lock(&self.state).credentials = credentials;
    }
    /// How many times `invalidate` was called.
    pub fn invalidate_count(&self) -> usize {
        lock(&self.state).invalidations
    }
    probe_api!();
}

#[async_trait]
impl AuthProvider for FakeAuthProvider {
    async fn credentials(&self) -> PortResult<Credentials> {
        self.probe.enter("credentials")?;
        Ok(lock(&self.state).credentials.clone())
    }
    async fn invalidate(&self) {
        self.probe.record("invalidate");
        lock(&self.state).invalidations += 1;
    }
}

/// [`BrowserLauncher`] that records the URLs it was asked to open.
#[derive(Debug, Clone, Default)]
pub struct FakeBrowserLauncher {
    probe: Probe,
}

impl FakeBrowserLauncher {
    /// A launcher that has opened nothing.
    pub fn new() -> Self {
        Self::default()
    }
    /// URLs opened so far, oldest first.
    pub fn opened(&self) -> Vec<String> {
        self.probe.calls()
    }
    probe_api!();
}

impl BrowserLauncher for FakeBrowserLauncher {
    fn open(&self, url: &str) -> PortResult<()> {
        self.probe.enter(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, PortError, SecretKind};

    fn key() -> SecretKey {
        SecretKey {
            account: AccountId::new("a"),
            kind: SecretKind::Password,
        }
    }

    #[test]
    fn clock_set_advance_and_share() {
        let c = FakeClock::new();
        assert_eq!(c.now(), Timestamp(0));
        let c2 = c.clone();
        c.advance(250);
        c2.advance(250);
        assert_eq!(c.now(), Timestamp(500));
        c.set(Timestamp::from_secs(3));
        assert_eq!(c2.now().as_secs(), 3);
        assert_eq!(FakeClock::at(Timestamp(7)).now(), Timestamp(7));
    }

    #[tokio::test]
    async fn secret_store_roundtrip() {
        let s = FakeSecretStore::new();
        assert!(s.is_empty());
        assert_eq!(s.get(&key()).await.unwrap(), None);
        s.set(&key(), Secret::new("pw")).await.unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s.get(&key()).await.unwrap().unwrap().expose(), "pw");
        assert_eq!(s.peek(&key()).unwrap().expose(), "pw");
        s.delete(&key()).await.unwrap();
        s.delete(&key()).await.unwrap();
        assert!(s.is_empty());
        s.insert(key(), Secret::new("x"));
        assert_eq!(s.len(), 1);
        assert_eq!(s.calls().len(), 5);
        s.clear_calls();
        assert!(s.calls().is_empty());
    }

    #[tokio::test]
    async fn secret_store_failures() {
        let s = FakeSecretStore::new();
        s.fail_next(PortError::Storage("locked".into()));
        assert!(s.get(&key()).await.is_err());
        s.fail_always(PortError::Storage("locked".into()));
        assert!(s.set(&key(), Secret::new("x")).await.is_err());
        assert!(s.delete(&key()).await.is_err());
        s.clear_failures();
        s.set_offline(true);
        assert!(matches!(s.get(&key()).await, Err(PortError::Offline(_))));
        s.set_offline(false);
        assert!(s.get(&key()).await.is_ok());
        assert_eq!(s.calls().len(), 1);
    }

    #[tokio::test]
    async fn auth_provider() {
        let a = FakeAuthProvider::default();
        assert!(matches!(
            a.credentials().await.unwrap(),
            Credentials::Password { .. }
        ));
        a.set_credentials(Credentials::OAuth2 {
            user: "u".into(),
            access_token: Secret::new("t"),
        });
        assert!(matches!(
            a.credentials().await.unwrap(),
            Credentials::OAuth2 { .. }
        ));
        a.invalidate().await;
        a.invalidate().await;
        assert_eq!(a.invalidate_count(), 2);
        a.fail_next(PortError::Auth("revoked".into()));
        assert_eq!(
            a.credentials().await,
            Err(PortError::Auth("revoked".into()))
        );
        assert_eq!(
            a.calls(),
            ["credentials", "credentials", "invalidate", "invalidate"]
        );
    }

    #[test]
    fn browser_launcher() {
        let b = FakeBrowserLauncher::new();
        b.open("https://a").unwrap();
        b.fail_next(PortError::Permanent("no browser".into()));
        assert!(b.open("https://b").is_err());
        b.open("https://c").unwrap();
        assert_eq!(b.opened(), ["https://a", "https://c"]);
        b.fail_always(PortError::Permanent("x".into()));
        assert!(b.open("d").is_err());
        b.clear_failures();
        b.set_offline(true);
        assert!(b.open("d").is_err());
        b.clear_calls();
        assert!(b.opened().is_empty());
    }
}
