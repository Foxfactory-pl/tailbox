//! [`OAuthClient`]: one provider's endpoints, scopes and client id.

use tailbox_core::config::OAuthOverrides;
use tailbox_core::{OAuthProvider, Secret};

/// Prefix of the built-in placeholder client ids. A client id starting with it cannot
/// sign in; see `docs/PROVIDERS.md` for registering your own (risk R1).
pub const PLACEHOLDER_PREFIX: &str = "tailbox-placeholder-";

/// Google client id compiled in from `TAILBOX_GOOGLE_CLIENT_ID` at build time, or a
/// placeholder. Overridable at run time with `[oauth] google_client_id` in `config.toml`.
pub const GOOGLE_CLIENT_ID: &str = match option_env!("TAILBOX_GOOGLE_CLIENT_ID") {
    Some(id) => id,
    None => "tailbox-placeholder-google.apps.googleusercontent.com",
};

/// Google's "client secret" for desktop clients (not actually secret, but required by
/// Google's token endpoint), from `TAILBOX_GOOGLE_CLIENT_SECRET` at build time.
const GOOGLE_CLIENT_SECRET: Option<&str> = option_env!("TAILBOX_GOOGLE_CLIENT_SECRET");

/// Microsoft (Entra ID) application id compiled in from `TAILBOX_MICROSOFT_CLIENT_ID`, or
/// a placeholder. Overridable with `[oauth] microsoft_client_id` in `config.toml`.
pub const MICROSOFT_CLIENT_ID: &str = match option_env!("TAILBOX_MICROSOFT_CLIENT_ID") {
    Some(id) => id,
    None => "tailbox-placeholder-microsoft",
};

/// Google's authorization endpoint.
pub const fn google_auth_url() -> &'static str {
    "https://accounts.google.com/o/oauth2/v2/auth"
}

/// Microsoft's multi-tenant (`common`) authorization endpoint (risk R2).
pub const fn microsoft_auth_url() -> &'static str {
    "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
}

/// Everything needed to talk to one provider's authorization server.
///
/// ```
/// use tailbox_auth::OAuthClient;
/// use tailbox_core::config::OAuthOverrides;
/// use tailbox_core::OAuthProvider;
///
/// let google = OAuthClient::google();
/// assert_eq!(google.scopes, ["https://mail.google.com/"]);
///
/// let overrides = OAuthOverrides { microsoft_client_id: Some("my-app-id".into()), ..Default::default() };
/// let ms = OAuthClient::from_config(OAuthProvider::Microsoft, &overrides);
/// assert_eq!(ms.client_id, "my-app-id");
/// assert!(!ms.is_placeholder());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthClient {
    /// Which provider this is.
    pub provider: OAuthProvider,
    /// Client (application) id.
    pub client_id: String,
    /// Client secret, for providers that want one even from public clients (Google).
    pub client_secret: Option<Secret>,
    /// Authorization endpoint (opened in the browser).
    pub auth_url: String,
    /// Token endpoint.
    pub token_url: String,
    /// Requested scopes.
    pub scopes: Vec<String>,
    /// Extra query parameters for the authorization URL.
    pub extra_params: Vec<(String, String)>,
}

impl OAuthClient {
    /// Google preset: scope `https://mail.google.com/`, offline access with a consent
    /// prompt so Google always returns a refresh token.
    pub fn google() -> Self {
        Self {
            provider: OAuthProvider::Google,
            client_id: GOOGLE_CLIENT_ID.to_string(),
            client_secret: GOOGLE_CLIENT_SECRET.map(Secret::new),
            auth_url: google_auth_url().to_string(),
            token_url: "https://oauth2.googleapis.com/token".to_string(),
            scopes: vec!["https://mail.google.com/".to_string()],
            extra_params: vec![
                ("access_type".to_string(), "offline".to_string()),
                ("prompt".to_string(), "consent".to_string()),
            ],
        }
    }

    /// Microsoft preset: multi-tenant `common` endpoint, scopes IMAP + SMTP +
    /// `offline_access` (the Outlook resource's full scope URIs).
    pub fn microsoft() -> Self {
        Self {
            provider: OAuthProvider::Microsoft,
            client_id: MICROSOFT_CLIENT_ID.to_string(),
            client_secret: None,
            auth_url: microsoft_auth_url().to_string(),
            token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".to_string(),
            scopes: vec![
                "https://outlook.office.com/IMAP.AccessAsUser.All".to_string(),
                "https://outlook.office.com/SMTP.Send".to_string(),
                "offline_access".to_string(),
            ],
            extra_params: Vec::new(),
        }
    }

    /// The preset for `provider`.
    pub fn preset(provider: OAuthProvider) -> Self {
        match provider {
            OAuthProvider::Google => Self::google(),
            OAuthProvider::Microsoft => Self::microsoft(),
        }
    }

    /// The preset for `provider` with the client id (and Google client secret) from the
    /// `[oauth]` section of `config.toml` applied. Empty overrides are ignored.
    pub fn from_config(provider: OAuthProvider, overrides: &OAuthOverrides) -> Self {
        let preset = Self::preset(provider);
        let non_empty = |v: &Option<String>| {
            v.as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
        };
        match provider {
            OAuthProvider::Google => {
                let mut c = match non_empty(&overrides.google_client_id) {
                    Some(id) => preset.with_client_id(id),
                    None => preset,
                };
                if let Some(secret) = non_empty(&overrides.google_client_secret) {
                    c.client_secret = Some(Secret::new(secret));
                }
                c
            }
            OAuthProvider::Microsoft => match non_empty(&overrides.microsoft_client_id) {
                Some(id) => preset.with_client_id(id),
                None => preset,
            },
        }
    }

    /// Replace the client id.
    #[must_use]
    pub fn with_client_id(mut self, client_id: impl Into<String>) -> Self {
        self.client_id = client_id.into();
        self
    }

    /// Replace the client secret.
    #[must_use]
    pub fn with_client_secret(mut self, secret: Option<Secret>) -> Self {
        self.client_secret = secret;
        self
    }

    /// Replace both endpoints (tests, or a self-hosted provider).
    #[must_use]
    pub fn with_endpoints(
        mut self,
        auth_url: impl Into<String>,
        token_url: impl Into<String>,
    ) -> Self {
        self.auth_url = auth_url.into();
        self.token_url = token_url.into();
        self
    }

    /// True while the client id is a built-in placeholder that cannot sign in.
    pub fn is_placeholder(&self) -> bool {
        self.client_id.starts_with(PLACEHOLDER_PREFIX) || self.client_id.trim().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets() {
        let g = OAuthClient::preset(OAuthProvider::Google);
        assert_eq!(g.provider, OAuthProvider::Google);
        assert_eq!(g.scopes, ["https://mail.google.com/"]);
        assert!(
            g.extra_params
                .contains(&("access_type".into(), "offline".into()))
        );
        assert_eq!(g.auth_url, google_auth_url());
        let m = OAuthClient::preset(OAuthProvider::Microsoft);
        assert!(m.auth_url.contains("/common/"));
        assert!(m.token_url.contains("/common/"));
        assert_eq!(
            m.scopes.join(" "),
            "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access"
        );
        assert!(m.client_secret.is_none());
        assert_eq!(m.auth_url, microsoft_auth_url());
        // Built without TAILBOX_*_CLIENT_ID, the ids are placeholders.
        if option_env!("TAILBOX_GOOGLE_CLIENT_ID").is_none() {
            assert!(g.is_placeholder());
        }
        if option_env!("TAILBOX_MICROSOFT_CLIENT_ID").is_none() {
            assert!(m.is_placeholder());
        }
    }

    #[test]
    fn overrides() {
        let o = OAuthOverrides {
            google_client_id: Some("gid.apps.googleusercontent.com".into()),
            google_client_secret: Some("GOCSPX-x".into()),
            microsoft_client_id: Some("  ".into()),
        };
        let g = OAuthClient::from_config(OAuthProvider::Google, &o);
        assert_eq!(g.client_id, "gid.apps.googleusercontent.com");
        assert_eq!(
            g.client_secret.as_ref().map(Secret::expose),
            Some("GOCSPX-x")
        );
        assert!(!g.is_placeholder());
        assert!(!format!("{g:?}").contains("GOCSPX"));
        let m = OAuthClient::from_config(OAuthProvider::Microsoft, &o);
        assert_eq!(m.client_id, MICROSOFT_CLIENT_ID);
        let m = OAuthClient::from_config(
            OAuthProvider::Microsoft,
            &OAuthOverrides {
                microsoft_client_id: Some("app".into()),
                ..Default::default()
            },
        );
        assert_eq!(m.client_id, "app");
        let g = OAuthClient::from_config(OAuthProvider::Google, &OAuthOverrides::default());
        assert_eq!(g.client_id, GOOGLE_CLIENT_ID);
        let c = OAuthClient::google()
            .with_client_id("")
            .with_client_secret(None)
            .with_endpoints("http://a/auth", "http://a/token");
        assert!(c.is_placeholder());
        assert_eq!(
            (c.auth_url.as_str(), c.token_url.as_str()),
            ("http://a/auth", "http://a/token")
        );
    }
}
