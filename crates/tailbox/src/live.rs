//! The live backend: [`Backend`] over `tailbox-sync`'s [`SyncHandle`] and
//! [`AccountSetupService`] over `tailbox-auth`'s [`AccountSetup`].
//!
//! ```text
//!  Store ─ Effect ─► LiveBackend::send ─► SyncHandle::apply ──► account actors (tokio)
//!                         │ Err(effect)                               │
//!                         ├─ PersistSettings ─► config.toml           │ Action
//!                         └─ Notify / ShowError ─► ui_effects()       ▼
//!  Store ◄─ BackendEvent ◄─ pump task: Action ─► BackendEvent::Action (+ Folders from the repo)
//! ```
//!
//! - **Start** ([`LiveBackend::start`], inside the tokio runtime): emits
//!   `Action::AccountsLoaded` with the configured accounts, starts the [`SyncRuntime`] (whose
//!   first event, `Action::RestoreOps`, follows), and adds one actor per account with the
//!   `AuthProvider` rebuilt from the keyring ([`AccountSetup::auth_provider`], using the login
//!   name kept in `config.toml`).
//! - **Folders**: the sync runtime only emits core actions. After `RestoreOps`, after every
//!   `HeadersSynced` of an account and after ops and sends finished, the pump reads the
//!   account's folders and counters from the [`MailRepository`] and emits
//!   [`BackendEvent::Folders`].
//! - **Setup** (`LiveSetup`, the [`Backend::setup`] service): `discover` keeps the drafts it found (they carry the login
//!   name), `test_password` / `sign_in_oauth` verify and store the secret through
//!   [`AccountSetup`] and keep the verified account, `finish` persists it in `config.toml`,
//!   starts its actor and emits `Action::AccountsLoaded`.
//! - **Adapters**: [`Wiring`] builds the protocol adapters of an account ([`TlsWiring`]:
//!   `TlsImapConnector` and `LettreSmtp`); [`SyncProbe`] is the [`ServerProbe`] `tailbox-auth`
//!   needs, on the same adapters.

use crate::backend::{
    AccountSetupService, Backend, BackendEvent, Discovered, DiscoverySource, FolderInfo, SetupError,
};
use crate::config::{AppConfig, ConfigStore, FsConfigFile};
use async_channel::{Receiver, Sender};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tailbox_auth::HttpClient;
use tailbox_auth::discovery::DiscoverySource as AuthSource;
use tailbox_auth::setup::{AccountDraft, AccountSetup, ServerProbe, SetupDeps, VerifiedAccount};
use tailbox_core::paths::Paths;
use tailbox_core::{
    Account, AccountId, Action, AuthKind, AuthProvider, BodyCache, BrowserLauncher, Clock,
    Credentials, Effect, FeatureFlags, MailRepository, OAuthProvider, OutboxStore, PortError,
    PortResult, SearchIndex, Secret, SecretStore, ServerCfg,
};
use tailbox_store::{BodyCacheDir, Store};
use tailbox_sync::connect::ImapConnector;
use tailbox_sync::imap::{TlsImapConnector, certs_from_pem};
use tailbox_sync::runtime::{AccountWiring, RuntimeDeps, SyncHandle, SyncRuntime};
use tailbox_sync::settings::SyncSettings;
use tailbox_sync::smtp::LettreSmtp;

#[cfg(test)]
mod tests;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// Adapters
// ---------------------------------------------------------------------------------------------

/// Builds the protocol adapters of an account.
pub trait Wiring: Send + Sync + std::fmt::Debug {
    /// The IMAP connector and SMTP port for `account`, authenticating through `auth`.
    fn wire(&self, account: &Account, auth: Arc<dyn AuthProvider>) -> AccountWiring;
}

/// Production [`Wiring`]: rustls IMAP and `lettre` SMTP, verified against the system trust
/// store plus an optional extra root (integration tests use a throw-away CA).
#[derive(Debug, Clone, Default)]
pub struct TlsWiring {
    extra_root_pem: Option<Vec<u8>>,
}

impl TlsWiring {
    /// Also trust the PEM certificate(s) in `pem`.
    ///
    /// # Errors
    /// [`PortError::Permanent`] when `pem` holds no certificate.
    pub fn with_extra_root_pem(pem: &[u8]) -> PortResult<Self> {
        certs_from_pem(pem)?;
        Ok(Self {
            extra_root_pem: Some(pem.to_vec()),
        })
    }

    fn imap(&self, server: &ServerCfg, auth: Arc<dyn AuthProvider>) -> TlsImapConnector {
        let imap = TlsImapConnector::new(server.clone(), auth);
        match &self.extra_root_pem {
            Some(pem) => imap.with_extra_roots(certs_from_pem(pem).unwrap_or_default()),
            None => imap,
        }
    }

    fn smtp(&self, server: &ServerCfg, auth: Arc<dyn AuthProvider>) -> LettreSmtp {
        let smtp = LettreSmtp::new(server.clone(), auth.clone());
        match &self.extra_root_pem {
            Some(pem) => smtp
                .with_extra_root_pem(pem)
                .unwrap_or_else(|_| LettreSmtp::new(server.clone(), auth)),
            None => smtp,
        }
    }
}

impl Wiring for TlsWiring {
    fn wire(&self, account: &Account, auth: Arc<dyn AuthProvider>) -> AccountWiring {
        AccountWiring {
            account: account.clone(),
            imap: Arc::new(self.imap(&account.imap, auth.clone())),
            smtp: Arc::new(self.smtp(&account.smtp, auth)),
        }
    }
}

/// An [`AuthProvider`] that always returns the same credentials (connection tests).
#[derive(Debug)]
struct StaticAuth(Credentials);

#[async_trait]
impl AuthProvider for StaticAuth {
    async fn credentials(&self) -> PortResult<Credentials> {
        Ok(self.0.clone())
    }
    async fn invalidate(&self) {}
}

/// [`ServerProbe`] on the sync crate's adapters: log in to IMAP (the session is dropped right
/// away), and connect plus authenticate to SMTP without sending.
#[derive(Debug, Clone, Default)]
pub struct SyncProbe {
    wiring: TlsWiring,
}

impl SyncProbe {
    /// A probe trusting what `wiring` trusts.
    pub fn new(wiring: TlsWiring) -> Self {
        Self { wiring }
    }
}

#[async_trait]
impl ServerProbe for SyncProbe {
    async fn check_imap(&self, server: &ServerCfg, credentials: &Credentials) -> PortResult<()> {
        let auth = Arc::new(StaticAuth(credentials.clone()));
        self.wiring.imap(server, auth).connect().await.map(drop)
    }

    async fn check_smtp(&self, server: &ServerCfg, credentials: &Credentials) -> PortResult<()> {
        let auth = Arc::new(StaticAuth(credentials.clone()));
        self.wiring.smtp(server, auth).check().await
    }
}

// ---------------------------------------------------------------------------------------------
// Storage and start-up
// ---------------------------------------------------------------------------------------------

/// The opened `tailbox-store` database and body cache.
#[derive(Debug, Clone)]
pub struct Storage {
    /// `$XDG_DATA_HOME/tailbox/tailbox.db`: repository, search index and outbox.
    pub store: Arc<Store>,
    /// `$XDG_CACHE_HOME/tailbox/bodies`.
    pub cache: Arc<BodyCacheDir>,
}

/// Open (or create) the database and the body cache under `paths`.
///
/// # Errors
/// A message naming the file that could not be opened.
pub fn open_storage(paths: &Paths, body_cache_max_mb: u64) -> Result<Storage, String> {
    let db = paths.database_file();
    std::fs::create_dir_all(&paths.data_dir)
        .map_err(|e| format!("cannot create {}: {e}", paths.data_dir.display()))?;
    let store = Store::open(&db).map_err(|e| format!("cannot open {}: {e}", db.display()))?;
    let bodies = paths.bodies_dir();
    let cache = BodyCacheDir::open_with_cap(&bodies, body_cache_max_mb.saturating_mul(1 << 20))
        .map_err(|e| format!("cannot open {}: {e}", bodies.display()))?;
    Ok(Storage {
        store: Arc::new(store),
        cache: Arc::new(cache),
    })
}

/// Sync tunables from the config: IDLE follows the notifications flag, the index scope
/// follows `[index]`.
pub fn sync_settings(config: &AppConfig) -> SyncSettings {
    SyncSettings {
        idle: config.core.features.notifications,
        index_trash: config.core.index.index_trash,
        index_spam: config.core.index.index_spam,
        ..SyncSettings::default()
    }
}

/// Open the user's files under `paths`: `config.toml`, then the database and the body cache
/// (capped by `[cache] body_cache_max_mb`). The keyring and HTTP client are opened by the
/// caller (`ui::widgets::app`), which then calls [`start_with`].
///
/// # Errors
/// A message for the user when the config cannot be read or parsed, or the storage cannot
/// be opened.
pub fn open_files(paths: &Paths) -> Result<(Arc<ConfigStore>, Storage), String> {
    let config = Arc::new(ConfigStore::load(Arc::new(FsConfigFile::new(
        paths.config_file(),
    )))?);
    let storage = open_storage(paths, config.get().core.cache.body_cache_max_mb)?;
    Ok((config, storage))
}

/// The outside-world ports [`start_with`] needs besides storage.
#[derive(Clone)]
pub struct Ports {
    /// Keyring.
    pub secrets: Arc<dyn SecretStore>,
    /// HTTPS for autoconfig and `OAuth2`.
    pub http: Arc<dyn HttpClient>,
    /// Opens the `OAuth2` sign-in page.
    pub browser: Arc<dyn BrowserLauncher>,
    /// Wall clock.
    pub clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Ports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ports").finish_non_exhaustive()
    }
}

/// Start the live backend on opened files and ports. Call inside the tokio runtime.
pub fn start_with(
    config: Arc<ConfigStore>,
    storage: &Storage,
    ports: Ports,
    wiring: TlsWiring,
) -> LiveBackend {
    let setup = AccountSetup::new(SetupDeps {
        http: ports.http,
        secrets: ports.secrets,
        browser: ports.browser,
        clock: ports.clock.clone(),
        probe: Arc::new(SyncProbe::new(wiring.clone())),
        oauth: config.get().core.oauth,
    });
    LiveBackend::start(LiveDeps {
        repo: storage.store.clone(),
        index: storage.store.clone(),
        cache: storage.cache.clone(),
        outbox: storage.store.clone(),
        clock: ports.clock,
        config,
        setup,
        wiring: Arc::new(wiring),
    })
}

// ---------------------------------------------------------------------------------------------
// The backend
// ---------------------------------------------------------------------------------------------

/// Everything [`LiveBackend::start`] wires together.
pub struct LiveDeps {
    /// Header cache, sync state and op queue.
    pub repo: Arc<dyn MailRepository>,
    /// Full-text index.
    pub index: Arc<dyn SearchIndex>,
    /// Raw message cache.
    pub cache: Arc<dyn BodyCache>,
    /// Unsent mail.
    pub outbox: Arc<dyn OutboxStore>,
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// `config.toml`.
    pub config: Arc<ConfigStore>,
    /// Account setup and the `AuthProvider`s of saved accounts.
    pub setup: AccountSetup,
    /// Protocol adapters per account.
    pub wiring: Arc<dyn Wiring>,
}

impl std::fmt::Debug for LiveDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveDeps").finish_non_exhaustive()
    }
}

/// State shared by the backend, its pump task and the setup service.
struct Shared {
    sync: SyncHandle,
    repo: Arc<dyn MailRepository>,
    config: Arc<ConfigStore>,
    setup: AccountSetup,
    wiring: Arc<dyn Wiring>,
    tx: Sender<BackendEvent>,
    ui_tx: Sender<Effect>,
    rt: tokio::runtime::Handle,
}

impl Shared {
    fn emit(&self, event: impl Into<BackendEvent>) {
        let _ = self.tx.try_send(event.into());
    }

    fn announce_accounts(&self) {
        self.emit(Action::AccountsLoaded(self.config.get().core.accounts));
    }

    fn add_to_sync(&self, account: &Account, auth: Arc<dyn AuthProvider>) {
        self.sync.add_account(self.wiring.wire(account, auth));
    }

    /// `Effect::PersistSettings`: write the flags to `config.toml` off the caller's thread.
    fn persist_settings(&self, flags: FeatureFlags) {
        let config = self.config.clone();
        let ui = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            if let Err(e) = config.update(|c| c.core.features = flags) {
                let _ = ui.try_send(Effect::ShowError(format!(
                    "Could not save the settings: {e}"
                )));
            }
        });
    }
}

/// Which accounts' folder counters to re-read after an event.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Refresh {
    None,
    One(AccountId),
    All,
}

fn refresh_after(action: &Action) -> Refresh {
    match action {
        Action::HeadersSynced { account, .. } => Refresh::One(account.clone()),
        Action::RestoreOps { .. }
        | Action::OpSucceeded(_)
        | Action::OpFailed { .. }
        | Action::SendFinished(_) => Refresh::All,
        _ => Refresh::None,
    }
}

/// The folders of `account` with their counters, from the repository. `total` counts the
/// messages known locally.
pub fn folder_infos(repo: &dyn MailRepository, account: &AccountId) -> PortResult<Vec<FolderInfo>> {
    let unread: HashMap<String, u32> = repo
        .unread_counts()?
        .into_iter()
        .filter(|(a, _, _)| a == account)
        .map(|(_, path, n)| (path, n))
        .collect();
    repo.mailboxes(account)?
        .into_iter()
        .map(|mailbox| {
            let total = repo.uids(account, &mailbox.path)?.len();
            Ok(FolderInfo {
                unread: unread.get(&mailbox.path).copied().unwrap_or(0),
                total: u32::try_from(total).unwrap_or(u32::MAX),
                mailbox,
            })
        })
        .collect()
}

async fn emit_folders(shared: &Shared, account: AccountId) {
    let repo = shared.repo.clone();
    let id = account.clone();
    let infos = tokio::task::spawn_blocking(move || folder_infos(repo.as_ref(), &id)).await;
    match infos {
        Ok(Ok(folders)) => shared.emit(BackendEvent::Folders { account, folders }),
        Ok(Err(e)) => tracing::warn!(%account, error = %e, "cannot read folders"),
        Err(e) => tracing::warn!(%account, error = %e, "folder task failed"),
    }
}

/// Forward the runtime's actions and add folder updates.
async fn pump(shared: Arc<Shared>, events: Receiver<Action>) {
    while let Ok(action) = events.recv().await {
        let refresh = refresh_after(&action);
        if shared.tx.send(action.into()).await.is_err() {
            break;
        }
        let accounts = match refresh {
            Refresh::None => continue,
            Refresh::One(id) => vec![id],
            Refresh::All => shared
                .config
                .get()
                .core
                .accounts
                .into_iter()
                .map(|a| a.id)
                .collect(),
        };
        for id in accounts {
            emit_folders(&shared, id).await;
        }
    }
}

/// [`Backend`] over the sync runtime.
pub struct LiveBackend {
    shared: Arc<Shared>,
    rx: Receiver<BackendEvent>,
    ui_rx: Receiver<Effect>,
    runtime: Mutex<Option<SyncRuntime>>,
    setup: Arc<LiveSetup>,
}

impl std::fmt::Debug for LiveBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveBackend")
            .field("sync", &self.shared.sync)
            .finish_non_exhaustive()
    }
}

impl LiveBackend {
    /// Start the sync runtime and one actor per configured account. Must run inside a tokio
    /// runtime. The first event is `Action::AccountsLoaded`, then `Action::RestoreOps`.
    pub fn start(deps: LiveDeps) -> Self {
        let config = deps.config.get();
        let (runtime, events) = SyncRuntime::start(RuntimeDeps {
            repo: deps.repo.clone(),
            index: deps.index,
            cache: deps.cache,
            clock: deps.clock,
            outbox: deps.outbox,
            settings: sync_settings(&config),
        });
        let (tx, rx) = async_channel::unbounded();
        let (ui_tx, ui_rx) = async_channel::unbounded();
        let shared = Arc::new(Shared {
            sync: runtime.handle(),
            repo: deps.repo,
            config: deps.config,
            setup: deps.setup,
            wiring: deps.wiring,
            tx,
            ui_tx,
            rt: tokio::runtime::Handle::current(),
        });
        shared.announce_accounts();
        for account in &config.core.accounts {
            let auth = shared
                .setup
                .auth_provider(account, config.username(&account.id));
            shared.add_to_sync(account, auth);
        }
        tokio::spawn(pump(shared.clone(), events));
        let setup = Arc::new(LiveSetup {
            shared: shared.clone(),
            drafts: Mutex::default(),
            verified: Mutex::default(),
        });
        Self {
            shared,
            rx,
            ui_rx,
            runtime: Mutex::new(Some(runtime)),
            setup,
        }
    }

    /// The effects the UI itself must handle: `Effect::Notify` (desktop notification) and
    /// `Effect::ShowError` (error toast). `PersistSettings` is handled here.
    pub fn ui_effects(&self) -> Receiver<Effect> {
        self.ui_rx.clone()
    }

    /// The current configuration (feature flags for the initial `AppState`, UI prefs).
    pub fn config(&self) -> AppConfig {
        self.shared.config.get()
    }

    /// The config store, for the preferences dialog.
    pub fn config_store(&self) -> Arc<ConfigStore> {
        self.shared.config.clone()
    }

    /// Stop the sync runtime (actors get a grace period). Later effects are dropped.
    pub async fn shutdown(&self) {
        let runtime = lock(&self.runtime).take();
        if let Some(rt) = runtime {
            rt.shutdown().await;
        }
    }
}

impl Backend for LiveBackend {
    fn send(&self, effect: Effect) {
        match self.shared.sync.apply(effect) {
            Ok(()) => {}
            Err(Effect::PersistSettings(flags)) => self.shared.persist_settings(flags),
            Err(other) => {
                let _ = self.shared.ui_tx.try_send(other);
            }
        }
    }

    fn events(&self) -> Receiver<BackendEvent> {
        self.rx.clone()
    }

    fn setup(&self) -> Arc<dyn AccountSetupService> {
        self.setup.clone()
    }
}

// ---------------------------------------------------------------------------------------------
// Account setup
// ---------------------------------------------------------------------------------------------

/// [`AccountSetupService`] over [`AccountSetup`].
struct LiveSetup {
    shared: Arc<Shared>,
    /// Drafts of the last discovery (they carry the login name).
    drafts: Mutex<Vec<AccountDraft>>,
    /// Accounts whose credentials were verified (and stored), waiting for `finish`.
    verified: Mutex<HashMap<AccountId, VerifiedAccount>>,
}

/// A user-facing message for a failed setup step.
fn setup_error(e: &PortError) -> SetupError {
    SetupError(match e {
        PortError::Auth(d) => format!("The server rejected the sign-in: {d}"),
        PortError::Offline(d) => format!("Cannot reach the server: {d}"),
        PortError::Transient(d) => format!("The server is temporarily unavailable: {d}"),
        other => format!("Setup failed: {other}"),
    })
}

const ALREADY_ADDED: &str = "This account is already added.";

impl LiveSetup {
    fn ensure_new(&self, id: &AccountId) -> Result<(), SetupError> {
        if self.shared.config.get().has_account(id) {
            Err(SetupError(ALREADY_ADDED.into()))
        } else {
            Ok(())
        }
    }

    /// The first auth kind that can be used: `OAuth2` only with a configured client id.
    fn usable_auth(&self, options: &[AuthKind]) -> AuthKind {
        let usable = |k: &&AuthKind| match k {
            AuthKind::Password => true,
            AuthKind::OAuth2(p) => !self.shared.setup.oauth_client(*p).is_placeholder(),
        };
        options
            .iter()
            .find(usable)
            .or_else(|| options.first())
            .copied()
            .unwrap_or(AuthKind::Password)
    }

    /// The draft for the account the form describes: the discovered draft for that address
    /// (for its login name) with the form's id, name and servers.
    fn draft_for(&self, account: &Account) -> AccountDraft {
        let drafts = lock(&self.drafts);
        let mut d = drafts
            .iter()
            .find(|d| d.email.eq_ignore_ascii_case(&account.email))
            .cloned()
            .unwrap_or_else(|| {
                AccountDraft::manual(&account.email, account.imap.clone(), account.smtp.clone())
            });
        d.id = account.id.clone();
        d.display_name.clone_from(&account.display_name);
        d.imap = account.imap.clone();
        d.smtp = account.smtp.clone();
        d
    }

    async fn verify(
        &self,
        account: &Account,
        password: &str,
    ) -> Result<VerifiedAccount, SetupError> {
        let draft = self.draft_for(account);
        self.shared
            .setup
            .verify_password(&[draft], Secret::new(password))
            .await
            .map_err(|e| setup_error(&e))
    }
}

#[async_trait]
impl AccountSetupService for LiveSetup {
    async fn discover(&self, email: &str) -> Result<Discovered, SetupError> {
        let drafts = self
            .shared
            .setup
            .discover(email)
            .await
            .map_err(|e| setup_error(&e))?;
        let Some(best) = drafts.first() else {
            return Err(SetupError(
                "No server settings were found for this address.".into(),
            ));
        };
        let found = Discovered {
            display_name: best.display_name.clone(),
            imap: best.imap.clone(),
            smtp: best.smtp.clone(),
            auth: self.usable_auth(&best.auth_options),
            source: match best.source {
                AuthSource::Builtin => DiscoverySource::BuiltIn,
                AuthSource::Autoconfig(_) => DiscoverySource::Autoconfig,
                AuthSource::Guess | AuthSource::Manual => DiscoverySource::Manual,
            },
        };
        *lock(&self.drafts) = drafts;
        Ok(found)
    }

    async fn test_password(&self, account: &Account, password: &str) -> Result<(), SetupError> {
        self.ensure_new(&account.id)?;
        let verified = self.verify(account, password).await?;
        lock(&self.verified).insert(account.id.clone(), verified);
        Ok(())
    }

    async fn sign_in_oauth(
        &self,
        account: &Account,
        provider: OAuthProvider,
    ) -> Result<(), SetupError> {
        self.ensure_new(&account.id)?;
        let draft = self.draft_for(account);
        let verified = self
            .shared
            .setup
            .sign_in_oauth(&draft, provider)
            .await
            .map_err(|e| setup_error(&e))?;
        lock(&self.verified).insert(account.id.clone(), verified);
        Ok(())
    }

    async fn finish(&self, account: Account, password: Option<String>) -> Result<(), SetupError> {
        self.ensure_new(&account.id)?;
        let pending = lock(&self.verified).remove(&account.id);
        let verified = match (pending, password) {
            (Some(v), _) => v,
            (None, Some(pw)) => self.verify(&account, &pw).await?,
            (None, None) => return Err(SetupError("Sign in first.".into())),
        };
        let account = Account {
            auth: verified.account.auth,
            ..account
        };
        let config = self.shared.config.clone();
        let (saved_account, username) = (account.clone(), verified.username.clone());
        let saved = tokio::task::spawn_blocking(move || {
            config.update(|c| c.upsert_account(saved_account, &username))
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        if let Err(e) = saved {
            // Do not leave a secret behind for an account that does not exist.
            let _ = self.shared.setup.forget(&account.id).await;
            return Err(SetupError(format!("Could not save the account: {e}")));
        }
        self.shared.add_to_sync(&account, verified.auth);
        self.shared.announce_accounts();
        Ok(())
    }
}
