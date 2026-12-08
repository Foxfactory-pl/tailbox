//! The browser sign-in (Authorization Code + PKCE + loopback) and token refresh.

use super::client::OAuthClient;
use super::loopback::Loopback;
use crate::http::{HttpClient, HttpRequest, HttpResponse};
use oauth2::basic::{BasicClient, BasicErrorResponseType, BasicTokenResponse};
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointNotSet,
    EndpointSet, PkceCodeChallenge, RedirectUrl, RefreshToken, RequestTokenError, Scope,
    TokenResponse, TokenUrl,
};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tailbox_core::{BrowserLauncher, Clock, PortError, PortResult, Secret, Timestamp};

/// How long [`sign_in`] waits for the browser redirect (DESIGN.md §6).
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Lifetime assumed when the token response has no `expires_in`.
const DEFAULT_LIFETIME_SECS: u64 = 3600;

/// Tokens returned by the authorization server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSet {
    /// Bearer token for XOAUTH2.
    pub access_token: Secret,
    /// Long-lived refresh token; always present after [`sign_in`], present after
    /// [`refresh`] only when the provider rotated it.
    pub refresh_token: Option<Secret>,
    /// When the access token expires.
    pub expires_at: Timestamp,
}

type ConfiguredClient =
    BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

fn oauth2_client(client: &OAuthClient, redirect: Option<String>) -> PortResult<ConfiguredClient> {
    let bad = |what: &str, e: &dyn std::fmt::Display| {
        PortError::Permanent(format!("invalid OAuth {what}: {e}"))
    };
    let auth_url =
        AuthUrl::new(client.auth_url.clone()).map_err(|e| bad("authorization URL", &e))?;
    let token_url = TokenUrl::new(client.token_url.clone()).map_err(|e| bad("token URL", &e))?;
    let mut c = BasicClient::new(ClientId::new(client.client_id.clone()))
        .set_auth_uri(auth_url)
        .set_token_uri(token_url)
        .set_auth_type(AuthType::RequestBody);
    if let Some(secret) = &client.client_secret {
        c = c.set_client_secret(ClientSecret::new(secret.expose().to_string()));
    }
    if let Some(redirect) = redirect {
        c = c.set_redirect_uri(RedirectUrl::new(redirect).map_err(|e| bad("redirect URI", &e))?);
    }
    Ok(c)
}

/// Run token requests through our [`HttpClient`] port. 5xx responses become
/// [`PortError::Transient`] here, before `oauth2` would misreport them as parse errors.
async fn send(http: &dyn HttpClient, request: HttpRequest) -> PortResult<HttpResponse> {
    let response = http.execute(request).await?;
    if response.status().is_server_error() {
        return Err(PortError::Transient(format!(
            "token endpoint: HTTP {}",
            response.status()
        )));
    }
    Ok(response)
}

/// Adapter from our port to `oauth2`'s client trait (a named type with a `Send` boxed
/// future; a closure would make the caller's future lose `Send`).
struct PortHttp<'a>(&'a dyn HttpClient);

impl<'c> oauth2::AsyncHttpClient<'c> for PortHttp<'_> {
    type Error = PortError;
    type Future = Pin<Box<dyn Future<Output = PortResult<HttpResponse>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(send(self.0, request))
    }
}

/// Map a token-endpoint failure. Response bodies are never included: they may hold tokens.
fn map_token_error(
    err: RequestTokenError<PortError, oauth2::basic::BasicErrorResponse>,
) -> PortError {
    match err {
        RequestTokenError::ServerResponse(r) => {
            let detail = r
                .error_description()
                .map(|d| format!(": {d}"))
                .unwrap_or_default();
            match r.error() {
                BasicErrorResponseType::InvalidGrant => PortError::Auth(format!(
                    "the sign-in expired or was revoked; sign in again (invalid_grant{detail})"
                )),
                BasicErrorResponseType::InvalidClient
                | BasicErrorResponseType::UnauthorizedClient => PortError::Permanent(format!(
                    "the OAuth client id was rejected ({}{detail}); see docs/PROVIDERS.md",
                    r.error()
                )),
                other => PortError::Permanent(format!("token request failed ({other}{detail})")),
            }
        }
        RequestTokenError::Request(e) => e,
        RequestTokenError::Parse(e, _body) => {
            PortError::Permanent(format!("unexpected token response: {}", e.inner()))
        }
        RequestTokenError::Other(msg) => {
            PortError::Transient(format!("token request failed: {msg}"))
        }
    }
}

fn token_set(response: &BasicTokenResponse, now: Timestamp) -> TokenSet {
    let lifetime = response
        .expires_in()
        .unwrap_or(Duration::from_secs(DEFAULT_LIFETIME_SECS));
    let lifetime_ms = i64::try_from(lifetime.as_millis()).unwrap_or(i64::MAX / 2);
    TokenSet {
        access_token: Secret::new(response.access_token().secret().clone()),
        refresh_token: response
            .refresh_token()
            .map(|t| Secret::new(t.secret().clone())),
        expires_at: now.plus_millis(lifetime_ms),
    }
}

/// Sign in through the system browser and return the tokens.
///
/// Binds the loopback listener, opens the authorization URL (PKCE S256 challenge,
/// random `state`, optional `login_hint`) through `browser`, waits up to
/// [`SIGN_IN_TIMEOUT`] for the redirect, checks `state`, and exchanges the code.
///
/// # Errors
/// [`PortError::Permanent`] when the client id is a placeholder (see
/// `docs/PROVIDERS.md`) or the provider rejects the client; [`PortError::Auth`] when the
/// user cancels, `state` does not match, the provider returns no refresh token, or the
/// wait times out; [`PortError::Offline`]/[`PortError::Transient`] for network trouble.
pub async fn sign_in(
    client: &OAuthClient,
    login_hint: Option<&str>,
    http: &dyn HttpClient,
    browser: &dyn BrowserLauncher,
    clock: &dyn Clock,
) -> PortResult<TokenSet> {
    sign_in_with_timeout(client, login_hint, http, browser, clock, SIGN_IN_TIMEOUT).await
}

/// [`sign_in`] with a custom timeout.
pub async fn sign_in_with_timeout(
    client: &OAuthClient,
    login_hint: Option<&str>,
    http: &dyn HttpClient,
    browser: &dyn BrowserLauncher,
    clock: &dyn Clock,
    timeout: Duration,
) -> PortResult<TokenSet> {
    if client.is_placeholder() {
        return Err(PortError::Permanent(format!(
            "no OAuth client id is configured for {:?}; set one in config.toml (see docs/PROVIDERS.md) or use an app password",
            client.provider
        )));
    }
    let listener = Loopback::bind().await?;
    let oauth = oauth2_client(client, Some(listener.redirect_uri()))?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let mut request = oauth
        .authorize_url(CsrfToken::new_random)
        .add_scopes(client.scopes.iter().cloned().map(Scope::new))
        .set_pkce_challenge(challenge);
    for (k, v) in &client.extra_params {
        request = request.add_extra_param(k.clone(), v.clone());
    }
    if let Some(hint) = login_hint {
        request = request.add_extra_param("login_hint", hint.to_string());
    }
    let (url, state) = request.url();
    tracing::info!(provider = ?client.provider, "opening the browser for OAuth sign-in");
    browser.open(url.as_str())?;
    let code = listener.wait_for_code(state.secret(), timeout).await?;
    let response = oauth
        .exchange_code(AuthorizationCode::new(code.into_inner()))
        .set_pkce_verifier(verifier)
        .request_async(&PortHttp(http))
        .await
        .map_err(map_token_error)?;
    let tokens = token_set(&response, clock.now());
    if tokens.refresh_token.is_none() {
        return Err(PortError::Auth(
            "the provider returned no refresh token; remove Tailbox's access in your account settings and sign in again".into(),
        ));
    }
    Ok(tokens)
}

/// Exchange a refresh token for a new access token (and possibly a rotated refresh token).
///
/// # Errors
/// [`PortError::Auth`] when the refresh token is expired or revoked (the user must sign
/// in again); others as for [`sign_in`].
pub async fn refresh(
    client: &OAuthClient,
    refresh_token: &Secret,
    http: &dyn HttpClient,
    clock: &dyn Clock,
) -> PortResult<TokenSet> {
    let oauth = oauth2_client(client, None)?;
    let token = RefreshToken::new(refresh_token.expose().to_string());
    let response = oauth
        .exchange_refresh_token(&token)
        .add_scopes(client.scopes.iter().cloned().map(Scope::new))
        .request_async(&PortHttp(http))
        .await
        .map_err(map_token_error)?;
    Ok(token_set(&response, clock.now()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests;
