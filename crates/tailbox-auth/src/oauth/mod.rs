//! `OAuth2` for Gmail and Microsoft 365 (ADR 0010).
//!
//! - [`OAuthClient`]: provider presets (endpoints, scopes, client id) with config overrides.
//! - [`sign_in`]: Authorization Code + PKCE in the system browser, redirected to a one-shot
//!   loopback listener on `127.0.0.1:<random port>` (RFC 8252), `state` checked, 5-minute
//!   timeout ([`SIGN_IN_TIMEOUT`]).
//! - [`refresh`]: trade a refresh token for a fresh access token.
//! - [`OAuth2Auth`]: the `AuthProvider` that caches the access token, refreshes it
//!   [`REFRESH_MARGIN_MS`] before expiry, shares one refresh between concurrent callers,
//!   and stores rotated refresh tokens in the `SecretStore`.
//! - [`xoauth2_string`] / [`xoauth2_base64`]: the SASL XOAUTH2 initial response.

mod client;
pub(crate) mod flow;
mod loopback;
mod provider;
mod xoauth2;

pub use client::{
    GOOGLE_CLIENT_ID, MICROSOFT_CLIENT_ID, OAuthClient, PLACEHOLDER_PREFIX, google_auth_url,
    microsoft_auth_url,
};
pub use flow::{SIGN_IN_TIMEOUT, TokenSet, refresh, sign_in, sign_in_with_timeout};
pub use provider::{OAuth2Auth, REFRESH_MARGIN_MS, refresh_token_key};
pub use xoauth2::{xoauth2_base64, xoauth2_string};
