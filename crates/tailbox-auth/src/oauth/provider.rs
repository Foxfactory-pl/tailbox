//! [`OAuth2Auth`]: the `AuthProvider` for `OAuth2` accounts.

use super::client::OAuthClient;
use super::flow::{TokenSet, refresh};
use crate::http::HttpClient;
use async_trait::async_trait;
use std::sync::Arc;
use tailbox_core::{
    AccountId, AuthProvider, Clock, Credentials, PortError, PortResult, Secret, SecretKey,
    SecretKind, SecretStore, Timestamp,
};
use tokio::sync::Mutex;

/// Access tokens are refreshed this long before they expire (60 s, DESIGN.md §2.6).
pub const REFRESH_MARGIN_MS: i64 = 60_000;

/// The secret-store key of an account's refresh token.
pub fn refresh_token_key(account: &AccountId) -> SecretKey {
    SecretKey {
        account: account.clone(),
        kind: SecretKind::RefreshToken,
    }
}

#[derive(Debug, Clone)]
struct AccessToken {
    token: Secret,
    expires_at: Timestamp,
}

/// [`AuthProvider`] handing out XOAUTH2 credentials with a fresh access token.
///
/// - The access token lives only in memory; the refresh token lives in the
///   [`SecretStore`] (key [`refresh_token_key`]).
/// - A cached token is used while `now < expires_at - 60 s` (time from the core
///   [`Clock`]); otherwise the refresh token is exchanged.
/// - All callers go through one async mutex, so concurrent `credentials()` calls during a
///   refresh wait for it and share its result: one token request, not N.
/// - A rotated refresh token returned by the provider replaces the stored one. If the store
///   write fails the new token is kept in memory and written again on a later call, and the
///   fresh access token is handed out regardless.
/// - [`AuthProvider::invalidate`] (after the server rejected the token) drops the cached
///   access token, so the next call refreshes.
/// - An expired or revoked refresh token yields [`PortError::Auth`]: the UI asks the user
///   to sign in again.
pub struct OAuth2Auth {
    user: String,
    client: OAuthClient,
    key: SecretKey,
    store: Arc<dyn SecretStore>,
    http: Arc<dyn HttpClient>,
    clock: Arc<dyn Clock>,
    cached: Mutex<Option<AccessToken>>,
    /// A rotated refresh token the store could not take yet. Only touched while `cached` is
    /// held. It is the live token (the provider may have invalidated the stored one), so it
    /// is used for the next refresh and written again on the next call.
    pending: Mutex<Option<Secret>>,
}

impl std::fmt::Debug for OAuth2Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuth2Auth")
            .field("user", &self.user)
            .field("account", &self.key.account)
            .field("provider", &self.client.provider)
            .finish_non_exhaustive()
    }
}

impl OAuth2Auth {
    /// Provider for `account` logging in as `user` (the e-mail address).
    pub fn new(
        account: &AccountId,
        user: impl Into<String>,
        client: OAuthClient,
        store: Arc<dyn SecretStore>,
        http: Arc<dyn HttpClient>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            user: user.into(),
            client,
            key: refresh_token_key(account),
            store,
            http,
            clock,
            cached: Mutex::new(None),
            pending: Mutex::new(None),
        }
    }

    /// Seed the in-memory access token (right after [`sign_in`](super::sign_in), so the
    /// first connection does not refresh at once). The refresh token is not stored here.
    pub async fn seed(&self, tokens: &TokenSet) {
        *self.cached.lock().await = Some(AccessToken {
            token: tokens.access_token.clone(),
            expires_at: tokens.expires_at,
        });
    }

    /// Store the refresh token of `tokens` for `account`.
    pub async fn save_refresh_token(
        store: &dyn SecretStore,
        account: &AccountId,
        tokens: &TokenSet,
    ) -> PortResult<()> {
        let token = tokens
            .refresh_token
            .clone()
            .ok_or_else(|| PortError::Auth("no refresh token to store".into()))?;
        store.set(&refresh_token_key(account), token).await
    }

    /// Write a rotated refresh token that is waiting for the store; keep it on failure.
    async fn flush_pending(&self, pending: &mut Option<Secret>) {
        let Some(token) = pending.clone() else { return };
        match self.store.set(&self.key, token).await {
            Ok(()) => *pending = None,
            Err(e) => tracing::warn!(
                account = %self.key.account,
                error = %e,
                "could not store the rotated refresh token; will retry"
            ),
        }
    }

    fn credentials_from(&self, token: &Secret) -> Credentials {
        Credentials::OAuth2 {
            user: self.user.clone(),
            access_token: token.clone(),
        }
    }
}

#[async_trait]
impl AuthProvider for OAuth2Auth {
    async fn credentials(&self) -> PortResult<Credentials> {
        let mut cached = self.cached.lock().await;
        let mut pending = self.pending.lock().await;
        self.flush_pending(&mut pending).await;
        let now = self.clock.now();
        if let Some(t) = cached.as_ref() {
            if now.0 < t.expires_at.0.saturating_sub(REFRESH_MARGIN_MS) {
                return Ok(self.credentials_from(&t.token));
            }
        }
        let refresh_token = match pending.clone() {
            Some(t) => t,
            None => self.store.get(&self.key).await?.ok_or_else(|| {
                PortError::Auth(format!("account {} is not signed in", self.key.account))
            })?,
        };
        tracing::debug!(account = %self.key.account, "refreshing OAuth access token");
        let tokens = refresh(
            &self.client,
            &refresh_token,
            self.http.as_ref(),
            self.clock.as_ref(),
        )
        .await?;
        let creds = self.credentials_from(&tokens.access_token);
        *cached = Some(AccessToken {
            token: tokens.access_token,
            expires_at: tokens.expires_at,
        });
        if let Some(rotated) = tokens.refresh_token.filter(|t| *t != refresh_token) {
            // The access token is already cached; a failing keyring must not lose the
            // rotated refresh token with it.
            *pending = Some(rotated);
            self.flush_pending(&mut pending).await;
        }
        Ok(creds)
    }

    async fn invalidate(&self) {
        self.cached.lock().await.take();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::oauth::flow::tests::{TOKEN_URL, TokenServer, test_client, token_json};
    use crate::testing::FakeHttp;
    use tailbox_core::testing::{FakeClock, FakeSecretStore};

    const T0: i64 = 1_000_000;

    struct Fx {
        http: FakeHttp,
        store: FakeSecretStore,
        clock: FakeClock,
        auth: Arc<OAuth2Auth>,
    }

    fn fx() -> Fx {
        let http = FakeHttp::new();
        let store = FakeSecretStore::new();
        let clock = FakeClock::at(Timestamp(T0));
        store.insert(refresh_token_key(&AccountId::new("a")), Secret::new("rt-1"));
        let auth = Arc::new(OAuth2Auth::new(
            &AccountId::new("a"),
            "me@gmail.com",
            test_client(),
            Arc::new(store.clone()),
            Arc::new(http.clone()),
            Arc::new(clock.clone()),
        ));
        Fx {
            http,
            store,
            clock,
            auth,
        }
    }

    fn token(c: &Credentials) -> String {
        match c {
            Credentials::OAuth2 { access_token, user } => {
                assert_eq!(user, "me@gmail.com");
                access_token.expose().to_string()
            }
            Credentials::Password { .. } => panic!("expected OAuth2 credentials"),
        }
    }

    fn tokens(access: &str, expires_at: i64) -> TokenSet {
        TokenSet {
            access_token: Secret::new(access),
            refresh_token: Some(Secret::new("rt-1")),
            expires_at: Timestamp(expires_at),
        }
    }

    #[tokio::test]
    async fn seeded_token_is_used_until_60_s_before_expiry() {
        let f = fx();
        f.http
            .on_post(TOKEN_URL, 200, token_json("at-2", None, Some(3600)));
        f.auth.seed(&tokens("at-1", T0 + 3_600_000)).await;
        assert_eq!(token(&f.auth.credentials().await.unwrap()), "at-1");
        f.clock
            .set(Timestamp(T0 + 3_600_000 - REFRESH_MARGIN_MS - 1));
        assert_eq!(token(&f.auth.credentials().await.unwrap()), "at-1");
        assert!(f.http.requests().is_empty());
        f.clock.advance(1); // exactly 60 s left: refresh
        assert_eq!(token(&f.auth.credentials().await.unwrap()), "at-2");
        assert_eq!(f.http.requests().len(), 1);
        // The refreshed token is cached for its own lifetime.
        f.clock.advance(3_000_000);
        assert_eq!(token(&f.auth.credentials().await.unwrap()), "at-2");
        assert_eq!(f.http.requests().len(), 1);
        // A non-rotating provider leaves the stored refresh token alone.
        assert!(!f.store.calls().iter().any(|c| c.starts_with("set")));
    }

    #[tokio::test]
    async fn expired_token_and_clock_jumps() {
        let f = fx();
        f.http
            .on_post(TOKEN_URL, 200, token_json("at-2", None, Some(3600)));
        f.auth.seed(&tokens("at-1", T0 - 1)).await;
        assert_eq!(token(&f.auth.credentials().await.unwrap()), "at-2");
        f.clock.set(Timestamp(T0 + 10 * 3_600_000)); // laptop resumed after 10 h
        f.auth.credentials().await.unwrap();
        assert_eq!(f.http.requests().len(), 2);
    }

    #[tokio::test]
    async fn rotated_refresh_token_replaces_the_stored_one() {
        let f = fx();
        f.http
            .on_post(TOKEN_URL, 200, token_json("at-2", Some("rt-2"), Some(3600)));
        f.http
            .on_post(TOKEN_URL, 200, token_json("at-3", Some("rt-2"), Some(3600)));
        f.auth.credentials().await.unwrap();
        let key = refresh_token_key(&AccountId::new("a"));
        assert_eq!(f.store.peek(&key).unwrap().expose(), "rt-2");
        f.auth.invalidate().await;
        assert_eq!(token(&f.auth.credentials().await.unwrap()), "at-3");
        let reqs = f.http.requests();
        assert_eq!(reqs[1].form_value("refresh_token").as_deref(), Some("rt-2"));
        // Same token returned again: no second write.
        assert_eq!(
            f.store
                .calls()
                .iter()
                .filter(|c| c.starts_with("set"))
                .count(),
            1
        );
    }

    /// A store whose first `set` fails.
    #[derive(Debug)]
    struct FlakySet {
        inner: FakeSecretStore,
        fail: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl SecretStore for FlakySet {
        async fn get(&self, key: &SecretKey) -> PortResult<Option<Secret>> {
            self.inner.get(key).await
        }
        async fn set(&self, key: &SecretKey, value: Secret) -> PortResult<()> {
            if self.fail.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return Err(PortError::Storage("keyring locked".into()));
            }
            self.inner.set(key, value).await
        }
        async fn delete(&self, key: &SecretKey) -> PortResult<()> {
            self.inner.delete(key).await
        }
    }

    #[tokio::test]
    async fn rotated_token_survives_a_failing_keyring_write() {
        let http = FakeHttp::new();
        let inner = FakeSecretStore::new();
        let key = refresh_token_key(&AccountId::new("a"));
        inner.insert(key.clone(), Secret::new("rt-1"));
        let store = Arc::new(FlakySet {
            inner: inner.clone(),
            fail: true.into(),
        });
        let clock = FakeClock::at(Timestamp(T0));
        let auth = OAuth2Auth::new(
            &AccountId::new("a"),
            "me@gmail.com",
            test_client(),
            store,
            Arc::new(http.clone()),
            Arc::new(clock.clone()),
        );
        http.on_post(TOKEN_URL, 200, token_json("at-2", Some("rt-2"), Some(3600)));
        http.on_post(TOKEN_URL, 200, token_json("at-3", Some("rt-3"), Some(3600)));
        // The access token is handed out although the store write failed.
        assert_eq!(token(&auth.credentials().await.unwrap()), "at-2");
        assert_eq!(inner.peek(&key).unwrap().expose(), "rt-1");
        // The next call retries the write while the cached token is still valid.
        assert_eq!(token(&auth.credentials().await.unwrap()), "at-2");
        assert_eq!(inner.peek(&key).unwrap().expose(), "rt-2");
        // A refresh after a failed write uses the rotated token, not the stale stored one.
        auth.invalidate().await;
        assert_eq!(token(&auth.credentials().await.unwrap()), "at-3");
        assert_eq!(
            http.requests()[1].form_value("refresh_token").as_deref(),
            Some("rt-2")
        );
    }

    #[tokio::test]
    async fn invalidate_forces_a_refresh() {
        let f = fx();
        f.http
            .on_post(TOKEN_URL, 200, token_json("at-2", None, Some(3600)));
        f.auth.seed(&tokens("at-1", T0 + 3_600_000)).await;
        f.auth.invalidate().await;
        assert_eq!(token(&f.auth.credentials().await.unwrap()), "at-2");
        assert_eq!(f.http.requests().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_callers_share_one_refresh() {
        let f = fx();
        f.http
            .on_post(TOKEN_URL, 200, token_json("shared", None, Some(3600)));
        let calls: Vec<_> = (0..32)
            .map(|_| {
                let auth = f.auth.clone();
                tokio::spawn(async move { auth.credentials().await })
            })
            .collect();
        for c in calls {
            assert_eq!(token(&c.await.unwrap().unwrap()), "shared");
        }
        assert_eq!(f.http.requests().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_callers_after_invalidate_still_share_one_refresh() {
        let f = fx();
        f.http
            .on_post(TOKEN_URL, 200, token_json("at-2", None, Some(3600)));
        f.auth.seed(&tokens("at-1", T0 + 3_600_000)).await;
        f.auth.invalidate().await;
        let calls: Vec<_> = (0..16)
            .map(|_| {
                let auth = f.auth.clone();
                tokio::spawn(async move { token(&auth.credentials().await.unwrap()) })
            })
            .collect();
        for c in calls {
            assert_eq!(c.await.unwrap(), "at-2");
        }
        assert_eq!(f.http.requests().len(), 1);
    }

    #[tokio::test]
    async fn failures() {
        let f = fx();
        // Revoked refresh token: Auth error, nothing cached, stored token kept.
        f.http
            .on_post(TOKEN_URL, 400, r#"{"error":"invalid_grant"}"#);
        assert!(matches!(
            f.auth.credentials().await,
            Err(PortError::Auth(_))
        ));
        assert!(
            f.store
                .peek(&refresh_token_key(&AccountId::new("a")))
                .is_some()
        );
        // Offline: retryable error.
        f.http.probe().fail_next(PortError::Offline("down".into()));
        assert!(matches!(
            f.auth.credentials().await,
            Err(PortError::Offline(_))
        ));
        // Keyring locked.
        f.store.fail_next(PortError::Storage("locked".into()));
        assert_eq!(
            f.auth.credentials().await,
            Err(PortError::Storage("locked".into()))
        );
        // A rotated token that cannot be stored: the fresh access token is still handed out and
        // the rotated refresh token is kept for a retry.
        let g = fx();
        g.http
            .on_post(TOKEN_URL, 200, token_json("at", Some("rt-9"), None));
        // `get` must pass and `set` fail: a store that only fails writes.
        let ro = ReadOnlyStore(g.store.clone());
        let auth = OAuth2Auth::new(
            &AccountId::new("a"),
            "me@gmail.com",
            test_client(),
            Arc::new(ro),
            Arc::new(g.http.clone()),
            Arc::new(g.clock.clone()),
        );
        assert_eq!(token(&auth.credentials().await.unwrap()), "at");
        assert!(auth.cached.lock().await.is_some());
        assert_eq!(auth.pending.lock().await.as_ref().unwrap().expose(), "rt-9");
    }

    struct ReadOnlyStore(FakeSecretStore);

    #[async_trait]
    impl SecretStore for ReadOnlyStore {
        async fn get(&self, key: &SecretKey) -> PortResult<Option<Secret>> {
            self.0.get(key).await
        }
        async fn set(&self, _: &SecretKey, _: Secret) -> PortResult<()> {
            Err(PortError::Storage("read-only".into()))
        }
        async fn delete(&self, key: &SecretKey) -> PortResult<()> {
            self.0.delete(key).await
        }
    }

    #[tokio::test]
    async fn not_signed_in() {
        let f = fx();
        f.store.clear_calls();
        tailbox_core::SecretStore::delete(&f.store, &refresh_token_key(&AccountId::new("a")))
            .await
            .unwrap();
        let err = f.auth.credentials().await.unwrap_err();
        assert_eq!(err, PortError::Auth("account a is not signed in".into()));
    }

    #[tokio::test]
    async fn save_refresh_token_and_debug() {
        let f = fx();
        let key = refresh_token_key(&AccountId::new("b"));
        OAuth2Auth::save_refresh_token(&f.store, &AccountId::new("b"), &tokens("at", 0))
            .await
            .unwrap();
        assert_eq!(f.store.peek(&key).unwrap().expose(), "rt-1");
        let mut no_rt = tokens("at", 0);
        no_rt.refresh_token = None;
        assert!(
            OAuth2Auth::save_refresh_token(&f.store, &AccountId::new("b"), &no_rt)
                .await
                .is_err()
        );
        f.auth
            .seed(&tokens("super-secret-at", T0 + 3_600_000))
            .await;
        let creds = f.auth.credentials().await.unwrap();
        let dbg = format!("{:?} {creds:?} {:?}", f.auth, tokens("super-secret-at", 0));
        assert!(dbg.contains("me@gmail.com") && dbg.contains("Google"));
        assert!(!dbg.contains("super-secret") && !dbg.contains("rt-1"));
    }

    #[tokio::test]
    async fn refresh_through_a_real_token_endpoint() {
        let server = TokenServer::start(vec![
            (200, token_json("at-a", Some("rt-2"), Some(3600))),
            (200, token_json("at-b", None, Some(3600))),
        ])
        .await;
        let store = FakeSecretStore::new();
        store.insert(refresh_token_key(&AccountId::new("a")), Secret::new("rt-1"));
        let clock = FakeClock::at(Timestamp(T0));
        let auth = OAuth2Auth::new(
            &AccountId::new("a"),
            "me@gmail.com",
            test_client().with_endpoints("https://auth.test/auth", server.url.clone()),
            Arc::new(store.clone()),
            Arc::new(crate::ReqwestHttp::new().unwrap()),
            Arc::new(clock.clone()),
        );
        assert_eq!(token(&auth.credentials().await.unwrap()), "at-a");
        clock.advance(3_600_000);
        assert_eq!(token(&auth.credentials().await.unwrap()), "at-b");
        let bodies = server.bodies.lock().unwrap().clone();
        assert!(bodies[0].contains("refresh_token=rt-1"));
        assert!(bodies[1].contains("refresh_token=rt-2"));
    }
}
