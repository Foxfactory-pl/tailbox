//! [`PasswordAuth`]: LOGIN/PLAIN credentials (password or app password) from the
//! secret store.

use async_trait::async_trait;
use std::sync::Arc;
use tailbox_core::{
    AccountId, AuthProvider, Credentials, PortError, PortResult, Secret, SecretKey, SecretKind,
    SecretStore,
};
use tokio::sync::Mutex;

/// [`AuthProvider`] for password accounts.
///
/// The password is read from the [`SecretStore`] on first use and kept in memory until
/// [`AuthProvider::invalidate`] (called by the sync engine after the server rejected
/// it), so a reconnect does not hit the keyring every time.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// use std::sync::Arc;
/// use tailbox_auth::PasswordAuth;
/// use tailbox_core::testing::FakeSecretStore;
/// use tailbox_core::{AccountId, AuthProvider, Credentials, Secret};
///
/// let store = Arc::new(FakeSecretStore::new());
/// let account = AccountId::new("acc-1");
/// PasswordAuth::save(store.as_ref(), &account, Secret::new("app-password")).await.unwrap();
/// let auth = PasswordAuth::new(&account, "me@example.org", store);
/// let Credentials::Password { user, password } = auth.credentials().await.unwrap() else { panic!() };
/// assert_eq!((user.as_str(), password.expose()), ("me@example.org", "app-password"));
/// # });
/// ```
pub struct PasswordAuth {
    user: String,
    key: SecretKey,
    store: Arc<dyn SecretStore>,
    cached: Mutex<Option<Secret>>,
}

impl std::fmt::Debug for PasswordAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordAuth")
            .field("user", &self.user)
            .field("account", &self.key.account)
            .finish_non_exhaustive()
    }
}

/// The secret-store key of an account's password.
pub fn password_key(account: &AccountId) -> SecretKey {
    SecretKey {
        account: account.clone(),
        kind: SecretKind::Password,
    }
}

impl PasswordAuth {
    /// Provider for `account`, logging in as `user`.
    pub fn new(account: &AccountId, user: impl Into<String>, store: Arc<dyn SecretStore>) -> Self {
        Self {
            user: user.into(),
            key: password_key(account),
            store,
            cached: Mutex::new(None),
        }
    }

    /// Store (or replace) the password of `account`.
    pub async fn save(
        store: &dyn SecretStore,
        account: &AccountId,
        password: Secret,
    ) -> PortResult<()> {
        store.set(&password_key(account), password).await
    }
}

#[async_trait]
impl AuthProvider for PasswordAuth {
    async fn credentials(&self) -> PortResult<Credentials> {
        let mut cached = self.cached.lock().await;
        let password = if let Some(p) = cached.as_ref() {
            p.clone()
        } else {
            let p = self.store.get(&self.key).await?.ok_or_else(|| {
                PortError::Auth(format!(
                    "no password stored for account {}",
                    self.key.account
                ))
            })?;
            *cached = Some(p.clone());
            p
        };
        Ok(Credentials::Password {
            user: self.user.clone(),
            password,
        })
    }

    async fn invalidate(&self) {
        self.cached.lock().await.take();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tailbox_core::testing::FakeSecretStore;

    fn setup() -> (FakeSecretStore, PasswordAuth) {
        let store = FakeSecretStore::new();
        let auth = PasswordAuth::new(&AccountId::new("a"), "u@x.pl", Arc::new(store.clone()));
        (store, auth)
    }

    #[tokio::test]
    async fn reads_once_then_caches_until_invalidated() {
        let (store, auth) = setup();
        store.insert(password_key(&AccountId::new("a")), Secret::new("pw1"));
        for _ in 0..3 {
            let c = auth.credentials().await.unwrap();
            assert_eq!(
                c,
                Credentials::Password {
                    user: "u@x.pl".into(),
                    password: Secret::new("pw1")
                }
            );
        }
        assert_eq!(store.calls().len(), 1);
        PasswordAuth::save(&store, &AccountId::new("a"), Secret::new("pw2"))
            .await
            .unwrap();
        auth.invalidate().await;
        let Credentials::Password { password, .. } = auth.credentials().await.unwrap() else {
            panic!("expected password credentials");
        };
        assert_eq!(password.expose(), "pw2");
    }

    #[tokio::test]
    async fn missing_password_and_store_errors() {
        let (store, auth) = setup();
        assert!(matches!(
            auth.credentials().await,
            Err(PortError::Auth(m)) if m.contains("no password stored for account a")
        ));
        store.fail_next(PortError::Storage("locked".into()));
        assert_eq!(
            auth.credentials().await,
            Err(PortError::Storage("locked".into()))
        );
    }

    #[tokio::test]
    async fn debug_never_shows_the_password() {
        let (store, auth) = setup();
        store.insert(password_key(&AccountId::new("a")), Secret::new("hunter2"));
        let creds = auth.credentials().await.unwrap();
        let dbg = format!("{auth:?} {creds:?}");
        assert!(dbg.contains("u@x.pl"));
        assert!(!dbg.contains("hunter2"));
    }
}
