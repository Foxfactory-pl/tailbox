//! [`AccountSetup`]: the account-setup API the GTK app drives.
//!
//! ```text
//! e-mail ──discover()──► [AccountDraft] ──user picks auth──┬─ verify_password(drafts, pw)
//!                        (best first)                      └─ sign_in_oauth(draft, provider)
//!                                                                 │
//!               probe IMAP + SMTP with the credentials (ServerProbe) ◄┘
//!               store the secret only after both succeed ──► VerifiedAccount
//! ```
//!
//! Connection tests go through the injected [`ServerProbe`] (the app implements it with
//! `tailbox-sync`'s IMAP/SMTP adapters), so this crate does not depend on `tailbox-sync`.
//! Secrets are written to the [`SecretStore`] only after the probe succeeded.

use crate::discovery::autoconfig::oauth_hosts_match;
use crate::discovery::{DiscoveredConfig, Discovery, DiscoverySource};
use crate::http::HttpClient;
use crate::oauth::{OAuth2Auth, OAuthClient, sign_in};
use crate::password::PasswordAuth;
use async_trait::async_trait;
use std::sync::Arc;
use tailbox_core::config::OAuthOverrides;
use tailbox_core::{
    Account, AccountId, AuthKind, AuthProvider, BrowserLauncher, Clock, Credentials, OAuthProvider,
    PortError, PortResult, Secret, SecretStore, ServerCfg,
};

/// Tests a connection to a server with given credentials: connect over TLS,
/// authenticate, disconnect. Implemented by the app on top of `tailbox-sync`.
#[async_trait]
pub trait ServerProbe: Send + Sync {
    /// Log in to the IMAP server. [`PortError::Auth`] means the server rejected the
    /// credentials; [`PortError::Offline`] means it could not be reached.
    async fn check_imap(&self, server: &ServerCfg, credentials: &Credentials) -> PortResult<()>;
    /// Authenticate to the SMTP server (no mail is sent).
    async fn check_smtp(&self, server: &ServerCfg, credentials: &Credentials) -> PortResult<()>;
}

/// Everything [`AccountSetup`] needs, as ports.
#[derive(Clone)]
pub struct SetupDeps {
    /// HTTP for autoconfig and the token endpoint ([`ReqwestHttp`](crate::ReqwestHttp)).
    pub http: Arc<dyn HttpClient>,
    /// Keyring ([`KeyringSecretStore`](crate::KeyringSecretStore)).
    pub secrets: Arc<dyn SecretStore>,
    /// Opens the sign-in page (`gtk::UriLauncher` in the app).
    pub browser: Arc<dyn BrowserLauncher>,
    /// Time source for token expiry.
    pub clock: Arc<dyn Clock>,
    /// Connection tests.
    pub probe: Arc<dyn ServerProbe>,
    /// `[oauth]` overrides from `config.toml`.
    pub oauth: OAuthOverrides,
}

impl std::fmt::Debug for SetupDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupDeps")
            .field("oauth", &self.oauth)
            .finish_non_exhaustive()
    }
}

/// An account being set up: settings chosen, credentials not verified yet. The UI may
/// edit any field (manual correction) before verifying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountDraft {
    /// Id the account will get (the lower-cased address by default).
    pub id: AccountId,
    /// Name shown in the sidebar (the address by default).
    pub display_name: String,
    /// The address.
    pub email: String,
    /// Login name for IMAP and SMTP.
    pub username: String,
    /// Incoming server.
    pub imap: ServerCfg,
    /// Outgoing server.
    pub smtp: ServerCfg,
    /// Auth kinds the provider supports, preferred first.
    pub auth_options: Vec<AuthKind>,
    /// Where the settings came from.
    pub source: DiscoverySource,
    /// Provider name, when known.
    pub provider: Option<String>,
    /// Hint for the user (e.g. "needs an app password").
    pub note: Option<String>,
}

impl AccountDraft {
    /// Draft from a discovery result.
    pub fn from_discovered(email: &str, cfg: &DiscoveredConfig) -> Self {
        let email = email.trim().to_string();
        Self {
            id: AccountId::new(email.to_lowercase()),
            display_name: email.clone(),
            username: cfg.username.clone(),
            email,
            imap: cfg.imap.clone(),
            smtp: cfg.smtp.clone(),
            auth_options: cfg.auth.clone(),
            source: cfg.source.clone(),
            provider: cfg.provider.clone(),
            note: cfg.note.clone(),
        }
    }

    /// Draft for manually entered servers (password auth, login = address).
    pub fn manual(email: &str, imap: ServerCfg, smtp: ServerCfg) -> Self {
        let email = email.trim().to_string();
        Self {
            id: AccountId::new(email.to_lowercase()),
            display_name: email.clone(),
            username: email.clone(),
            email,
            imap,
            smtp,
            auth_options: vec![AuthKind::Password],
            source: DiscoverySource::Manual,
            provider: None,
            note: None,
        }
    }

    /// The core account this draft becomes with `auth`.
    pub fn to_account(&self, auth: AuthKind) -> Account {
        Account {
            id: self.id.clone(),
            display_name: self.display_name.clone(),
            email: self.email.clone(),
            imap: self.imap.clone(),
            smtp: self.smtp.clone(),
            auth,
            special_folders: Vec::new(),
        }
    }
}

/// A verified account: settings that worked, credentials stored, and a ready
/// [`AuthProvider`] to hand to the sync engine.
#[derive(Clone)]
pub struct VerifiedAccount {
    /// The account to save in `config.toml`.
    pub account: Account,
    /// The login name that worked.
    pub username: String,
    /// Credentials source for the sync engine (an `OAuth2` one is already holding the
    /// fresh access token).
    pub auth: Arc<dyn AuthProvider>,
}

impl std::fmt::Debug for VerifiedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedAccount")
            .field("account", &self.account)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// The account-setup flow.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// use std::sync::Arc;
/// use tailbox_auth::setup::{AccountSetup, SetupDeps};
/// use tailbox_auth::testing::{FakeHttp, FakeServerProbe};
/// use tailbox_core::testing::{FakeBrowserLauncher, FakeClock, FakeSecretStore};
/// use tailbox_core::{AuthKind, Secret};
///
/// let secrets = FakeSecretStore::new();
/// let setup = AccountSetup::new(SetupDeps {
///     http: Arc::new(FakeHttp::new()),
///     secrets: Arc::new(secrets.clone()),
///     browser: Arc::new(FakeBrowserLauncher::new()),
///     clock: Arc::new(FakeClock::new()),
///     probe: Arc::new(FakeServerProbe::new()),
///     oauth: Default::default(),
/// });
/// let drafts = setup.discover("jan@wp.pl").await.unwrap();      // built-in table: WP
/// assert_eq!(drafts[0].auth_options, [AuthKind::Password]);
/// let verified = setup.verify_password(&drafts, Secret::new("pw")).await.unwrap();
/// assert_eq!(verified.account.imap.host, "imap.wp.pl");
/// assert_eq!(secrets.len(), 1);                                 // stored after the probe passed
/// # });
/// ```
#[derive(Debug, Clone)]
pub struct AccountSetup {
    deps: SetupDeps,
    discovery: Discovery,
}

impl AccountSetup {
    /// A setup flow on the given ports.
    pub fn new(deps: SetupDeps) -> Self {
        let discovery = Discovery::new(deps.http.clone());
        Self { deps, discovery }
    }

    /// Step 1: candidate settings for `email`, best first (see [`Discovery::discover`]).
    /// Guessed candidates have `source == DiscoverySource::Guess`; pass them all to
    /// [`AccountSetup::verify_password`], which tries them in order.
    pub async fn discover(&self, email: &str) -> PortResult<Vec<AccountDraft>> {
        let found = self.discovery.discover(email).await?;
        Ok(found
            .iter()
            .map(|cfg| AccountDraft::from_discovered(email, cfg))
            .collect())
    }

    /// The `OAuth2` client for `provider` with the config overrides applied. The UI can
    /// check [`OAuthClient::is_placeholder`] to hide the OAuth button when no client id
    /// is configured.
    pub fn oauth_client(&self, provider: OAuthProvider) -> OAuthClient {
        OAuthClient::from_config(provider, &self.deps.oauth)
    }

    async fn probe(&self, draft: &AccountDraft, creds: &Credentials) -> PortResult<()> {
        self.deps.probe.check_imap(&draft.imap, creds).await?;
        self.deps.probe.check_smtp(&draft.smtp, creds).await
    }

    /// Step 2a: verify a password (or app password) against the candidates in order and
    /// store it. A candidate that cannot be reached (`Offline`/`Transient`) is skipped;
    /// a rejected password (`Auth`) or other error stops at once, since another guessed
    /// host would not make the password right.
    ///
    /// # Errors
    /// [`PortError::Permanent`] for an empty candidate list; otherwise the error of the
    /// last candidate tried. Nothing is stored on error.
    pub async fn verify_password(
        &self,
        candidates: &[AccountDraft],
        password: Secret,
    ) -> PortResult<VerifiedAccount> {
        let mut last = PortError::Permanent("no server settings to try".into());
        for draft in candidates {
            let creds = Credentials::Password {
                user: draft.username.clone(),
                password: password.clone(),
            };
            match self.probe(draft, &creds).await {
                Ok(()) => {
                    PasswordAuth::save(self.deps.secrets.as_ref(), &draft.id, password).await?;
                    let auth = PasswordAuth::new(
                        &draft.id,
                        draft.username.clone(),
                        self.deps.secrets.clone(),
                    );
                    return Ok(VerifiedAccount {
                        account: draft.to_account(AuthKind::Password),
                        username: draft.username.clone(),
                        auth: Arc::new(auth),
                    });
                }
                Err(e) if e.is_retryable() => {
                    tracing::debug!(host = %draft.imap.host, error = %e, "candidate unreachable");
                    last = e;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// Step 2b: sign in with `OAuth2` in the browser, verify the token against both
    /// servers, then store the refresh token.
    ///
    /// # Errors
    /// [`PortError::Permanent`] when the draft's IMAP or SMTP host does not belong to
    /// `provider` (the token would be sent to a foreign host); see [`crate::oauth::sign_in`];
    /// plus the probe's errors. Nothing is stored on error.
    pub async fn sign_in_oauth(
        &self,
        draft: &AccountDraft,
        provider: OAuthProvider,
    ) -> PortResult<VerifiedAccount> {
        if !oauth_hosts_match(provider, &draft.imap.host, &draft.smtp.host) {
            return Err(PortError::Permanent(format!(
                "OAuth2 sign-in is only possible with the provider's own servers, not {} / {}",
                draft.imap.host, draft.smtp.host
            )));
        }
        let client = self.oauth_client(provider);
        let tokens = sign_in(
            &client,
            Some(&draft.email),
            self.deps.http.as_ref(),
            self.deps.browser.as_ref(),
            self.deps.clock.as_ref(),
        )
        .await?;
        let creds = Credentials::OAuth2 {
            user: draft.email.clone(),
            access_token: tokens.access_token.clone(),
        };
        self.probe(draft, &creds).await?;
        OAuth2Auth::save_refresh_token(self.deps.secrets.as_ref(), &draft.id, &tokens).await?;
        let auth = self.oauth_provider(&draft.id, &draft.email, client);
        auth.seed(&tokens).await;
        Ok(VerifiedAccount {
            account: draft.to_account(AuthKind::OAuth2(provider)),
            username: draft.email.clone(),
            auth: Arc::new(auth),
        })
    }

    fn oauth_provider(&self, id: &AccountId, user: &str, client: OAuthClient) -> OAuth2Auth {
        OAuth2Auth::new(
            id,
            user,
            client,
            self.deps.secrets.clone(),
            self.deps.http.clone(),
            self.deps.clock.clone(),
        )
    }

    /// The [`AuthProvider`] for a saved account (at app start), logging in as `username`
    /// or, when `None`, as the account's e-mail address.
    pub fn auth_provider(
        &self,
        account: &Account,
        username: Option<&str>,
    ) -> Arc<dyn AuthProvider> {
        let user = username.unwrap_or(&account.email);
        match account.auth {
            AuthKind::Password => Arc::new(PasswordAuth::new(
                &account.id,
                user,
                self.deps.secrets.clone(),
            )),
            AuthKind::OAuth2(p) => {
                Arc::new(self.oauth_provider(&account.id, user, self.oauth_client(p)))
            }
        }
    }

    /// Delete an account's secrets (password and refresh token) when it is removed.
    pub async fn forget(&self, account: &AccountId) -> PortResult<()> {
        self.deps
            .secrets
            .delete(&crate::password::password_key(account))
            .await?;
        self.deps
            .secrets
            .delete(&crate::oauth::refresh_token_key(account))
            .await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
