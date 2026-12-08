//! The seam between the UI and everything that talks to servers.
//!
//! The UI never sees IMAP, SMTP or the keyring. It sends core [`Effect`]s to a [`Backend`] and
//! receives [`BackendEvent`]s, which become core [`Action`]s again. Account setup goes through
//! [`AccountSetupService`]. The shapes deliberately mirror what `tailbox-sync` (an account
//! actor handle that takes effects and emits events) and `tailbox-auth` (`AccountSetup`:
//! discovery, password test, `OAuth2`) provide; `docs/ARCHITECTURE.md` ("Plugging in the real
//! backend") spells out the adapter.

use async_trait::async_trait;
use tailbox_core::{
    Account, AccountId, Action, AuthKind, Effect, Mailbox, OAuthProvider, ServerCfg,
};

/// A folder together with the counters the sidebar shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderInfo {
    /// The folder and its sync state.
    pub mailbox: Mailbox,
    /// Unread messages (server-side count, not only the loaded rows).
    pub unread: u32,
    /// Total messages.
    pub total: u32,
}

/// Something the backend tells the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendEvent {
    /// A plain core event ([`Action::HeadersSynced`], [`Action::BodyFetched`], ...).
    Action(Action),
    /// The folder list of an account (with counters) changed.
    Folders {
        /// Account the folders belong to.
        account: AccountId,
        /// All folders of the account.
        folders: Vec<FolderInfo>,
    },
}

impl From<Action> for BackendEvent {
    fn from(a: Action) -> Self {
        Self::Action(a)
    }
}

/// The account engine as the UI sees it.
///
/// Real implementation: a thin adapter over the `tailbox-sync` handle. Both methods must return
/// quickly; work happens on the runtime and results come back through [`Backend::events`].
pub trait Backend: Send + Sync + 'static {
    /// Hand an effect to the engine. Never blocks.
    fn send(&self, effect: Effect);
    /// The stream of events. Called once; the first events describe the configured accounts.
    fn events(&self) -> async_channel::Receiver<BackendEvent>;
    /// The account setup service (discovery, sign-in, connection test).
    fn setup(&self) -> std::sync::Arc<dyn AccountSetupService>;
}

/// Server settings found for an e-mail address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// Name for the account (usually the domain or provider).
    pub display_name: String,
    /// IMAP settings.
    pub imap: ServerCfg,
    /// SMTP settings.
    pub smtp: ServerCfg,
    /// How the provider wants you to sign in.
    pub auth: AuthKind,
    /// Where the settings came from, shown as a hint ("Built-in provider list").
    pub source: DiscoverySource,
}

/// Where [`Discovered`] settings came from (DESIGN.md §1.2: table, ISPDB, manual).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoverySource {
    /// Tailbox's built-in provider table.
    BuiltIn,
    /// Thunderbird's autoconfiguration database.
    Autoconfig,
    /// Nothing found; the user fills the form in.
    Manual,
}

/// Why a setup step failed. The message is shown to the user as is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SetupError(pub String);

/// What the setup flow needs from the auth/sync layer (M3's `AccountSetup`).
#[async_trait]
pub trait AccountSetupService: Send + Sync {
    /// Find server settings for `email`. Falls back to [`DiscoverySource::Manual`] defaults.
    async fn discover(&self, email: &str) -> Result<Discovered, SetupError>;
    /// Log in with a password (or app password) to prove the settings work. Does not store
    /// anything.
    async fn test_password(&self, account: &Account, password: &str) -> Result<(), SetupError>;
    /// Run the `OAuth2` flow in the system browser. Returns when the user finished or gave up.
    async fn sign_in_oauth(
        &self,
        account: &Account,
        provider: OAuthProvider,
    ) -> Result<(), SetupError>;
    /// Store the secret, persist the account and start syncing it. The account then appears via
    /// [`Action::AccountsLoaded`].
    async fn finish(&self, account: Account, password: Option<String>) -> Result<(), SetupError>;
}
