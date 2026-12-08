//! `tailbox-auth`: authentication, secrets and server autodiscovery for Tailbox.
//!
//! This crate depends only on `tailbox-core` (DESIGN.md §2.2). It implements the core
//! ports [`AuthProvider`](tailbox_core::AuthProvider) and
//! [`SecretStore`](tailbox_core::SecretStore) and offers the account-setup API that the
//! GTK app drives.
//!
//! | Module | What it does |
//! |---|---|
//! | [`secrets`] | [`KeyringSecretStore`]: the `SecretStore` on `oo7` (Secret Service, or the Flatpak portal) |
//! | [`password`] | [`PasswordAuth`]: LOGIN/PLAIN credentials read from the secret store |
//! | [`oauth`] | [`OAuth2Auth`] and [`OAuthClient`] presets: PKCE + loopback sign-in, token refresh, XOAUTH2 |
//! | [`discovery`] | server settings for an address: built-in table, autoconfig/ISPDB, hostname guesses |
//! | [`setup`] | [`AccountSetup`]: e-mail → settings → auth kind → verified, stored credentials |
//! | [`http`] | the [`HttpClient`] port used by OAuth and discovery, and its `reqwest` adapter |
//! | [`Redacted`] | wrapper that keeps secrets out of `Debug`, `Display` and logs |
//!
//! Nothing here touches the network or the keyring in unit tests: every dependency is a
//! port (`HttpClient`, `SecretStore`, `Clock`, `BrowserLauncher`, [`ServerProbe`]) with a
//! fake in `tailbox_core::testing` or in `tailbox_auth::testing` (Cargo feature `test-fakes`).
#![deny(missing_docs)]
// `assert!(x.is_empty())` reads better in tests than comparing with an empty literal.
#![cfg_attr(test, allow(clippy::assert_is_empty))]

pub mod discovery;
pub mod http;
pub mod oauth;
pub mod password;
mod redacted;
pub mod secrets;
pub mod setup;
#[cfg(any(test, feature = "test-fakes"))]
pub mod testing;

pub use discovery::{DiscoveredConfig, Discovery, DiscoverySource};
pub use http::{HttpClient, ReqwestHttp};
pub use oauth::{OAuth2Auth, OAuthClient, TokenSet, xoauth2_base64, xoauth2_string};
pub use password::PasswordAuth;
pub use redacted::Redacted;
pub use secrets::KeyringSecretStore;
pub use setup::{AccountDraft, AccountSetup, ServerProbe, SetupDeps, VerifiedAccount};
