//! Serde/TOML model of `config.toml`. No file IO: callers read and write the text.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{Account, FeatureFlags};

/// Errors from reading or writing config text.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The text is not valid TOML or does not match the model.
    #[error("invalid config: {0}")]
    Parse(#[from] toml::de::Error),
    /// The config could not be serialised.
    #[error("cannot serialise config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Preferred colour scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorScheme {
    /// Follow the desktop setting.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// Appearance settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Colour scheme.
    pub color_scheme: ColorScheme,
    /// Enable animations.
    pub animations: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            color_scheme: ColorScheme::System,
            animations: true,
        }
    }
}

/// Cache limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    /// Maximum size of the message body cache in MiB.
    pub body_cache_max_mb: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            body_cache_max_mb: 500,
        }
    }
}

/// Optional OAuth client overrides (otherwise the built-in ids are used).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OAuthOverrides {
    /// Google client id.
    pub google_client_id: Option<String>,
    /// Google client secret that goes with `google_client_id` (Google requires one even
    /// for desktop clients, where it is not actually secret).
    pub google_client_secret: Option<String>,
    /// Microsoft client id.
    pub microsoft_client_id: Option<String>,
}

/// Which special folders are included in the search index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexConfig {
    /// Index the Trash folder.
    pub index_trash: bool,
    /// Index the Junk/Spam folder.
    pub index_spam: bool,
}

/// The whole configuration file. Every section is optional.
///
/// ```
/// use tailbox_core::config::Config;
/// let c = Config::from_toml("[cache]\nbody_cache_max_mb = 100\n").unwrap();
/// assert_eq!(c.cache.body_cache_max_mb, 100);
/// assert!(c.ui.animations);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Configured accounts.
    pub accounts: Vec<Account>,
    /// Feature toggles.
    pub features: FeatureFlags,
    /// Appearance.
    pub ui: UiConfig,
    /// Cache limits.
    pub cache: CacheConfig,
    /// OAuth client id overrides.
    pub oauth: OAuthOverrides,
    /// Search index scope.
    pub index: IndexConfig,
}

impl Config {
    /// Parse TOML text. Missing sections and fields take defaults; unknown keys are ignored.
    ///
    /// # Errors
    /// [`ConfigError::Parse`] when the text is invalid.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        Ok(toml::from_str(text)?)
    }

    /// Serialise to TOML text.
    ///
    /// # Errors
    /// [`ConfigError::Serialize`] when a value cannot be represented.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Semantic checks; returns human-readable problems (empty when valid).
    pub fn validate(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut seen = HashSet::new();
        for a in &self.accounts {
            let id = a.id.as_str();
            if !seen.insert(id) {
                problems.push(format!("duplicate account id `{id}`"));
            }
            for (name, s) in [("imap", &a.imap), ("smtp", &a.smtp)] {
                if s.host.trim().is_empty() {
                    problems.push(format!("account `{id}`: {name} host is empty"));
                }
                if s.port == 0 {
                    problems.push(format!("account `{id}`: {name} port must not be 0"));
                }
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, AuthKind, OAuthProvider, Security, ServerCfg};
    use serde::ser::Error as _;

    fn server(host: &str, port: u16) -> ServerCfg {
        ServerCfg {
            host: host.into(),
            port,
            security: Security::Tls,
        }
    }

    fn account(id: &str) -> Account {
        Account {
            id: AccountId::new(id),
            display_name: "Me".into(),
            email: "me@example.com".into(),
            imap: server("imap.example.com", 993),
            smtp: server("smtp.example.com", 465),
            auth: AuthKind::Password,
            special_folders: vec![],
        }
    }

    #[test]
    fn empty_is_default() {
        let c = Config::from_toml("").unwrap();
        assert_eq!(c, Config::default());
        assert_eq!(c.cache.body_cache_max_mb, 500);
        assert!(c.ui.animations);
        assert_eq!(c.ui.color_scheme, ColorScheme::System);
        assert_eq!(c.features, FeatureFlags::default());
        assert!(!c.index.index_trash && !c.index.index_spam);
        assert_eq!(c.validate(), Vec::<String>::new());
    }

    #[test]
    fn round_trip() {
        let mut c = Config::default();
        let mut a = account("a");
        a.auth = AuthKind::OAuth2(OAuthProvider::Google);
        a.special_folders = vec![(crate::MailboxRole::Archive, "Old".into())];
        c.accounts = vec![a, account("b")];
        c.features.threading = true;
        c.features.notifications = false;
        c.ui = UiConfig {
            color_scheme: ColorScheme::Dark,
            animations: false,
        };
        c.cache.body_cache_max_mb = 42;
        c.oauth.google_client_id = Some("gid".into());
        c.oauth.google_client_secret = Some("gsecret".into());
        c.index = IndexConfig {
            index_trash: true,
            index_spam: true,
        };
        let text = c.to_toml().unwrap();
        assert_eq!(Config::from_toml(&text).unwrap(), c);
    }

    #[test]
    fn partial_files() {
        let c = Config::from_toml("[features]\nstar = true\n\n[ui]\ncolor_scheme = \"light\"\n")
            .unwrap();
        assert!(c.features.star);
        assert!(c.features.notifications && c.features.folder_tree);
        assert_eq!(
            c.ui,
            UiConfig {
                color_scheme: ColorScheme::Light,
                animations: true
            }
        );
        let c = Config::from_toml("[index]\nindex_spam = true\n").unwrap();
        assert!(c.index.index_spam && !c.index.index_trash);
    }

    #[test]
    fn unknown_keys_ignored() {
        let c = Config::from_toml("future = 1\n[ui]\nsparkle = true\n[nope]\nx = 1\n").unwrap();
        assert_eq!(c, Config::default());
    }

    #[test]
    fn invalid_toml_errors() {
        let e = Config::from_toml("this is = = not toml").unwrap_err();
        assert!(matches!(e, ConfigError::Parse(_)));
        assert!(e.to_string().starts_with("invalid config"));
        assert!(Config::from_toml("[ui]\ncolor_scheme = \"neon\"\n").is_err());
        assert!(Config::from_toml("[cache]\nbody_cache_max_mb = -1\n").is_err());
    }

    #[test]
    fn parses_account_from_text() {
        let text = r#"
[[accounts]]
id = "work"
display_name = "Work"
email = "w@example.com"
auth = { kind = "oauth2", provider = "microsoft" }
[accounts.imap]
host = "outlook.office365.com"
port = 993
security = "tls"
[accounts.smtp]
host = "smtp.office365.com"
port = 587
security = "starttls"
"#;
        let c = Config::from_toml(text).unwrap();
        assert_eq!(c.accounts.len(), 1);
        assert_eq!(
            c.accounts[0].auth,
            AuthKind::OAuth2(OAuthProvider::Microsoft)
        );
        assert_eq!(c.accounts[0].smtp.security, Security::StartTls);
        assert_eq!(c.validate(), Vec::<String>::new());
    }

    #[test]
    fn serialize_error_display() {
        let e = ConfigError::from(toml::ser::Error::custom("boom"));
        assert!(e.to_string().contains("boom"));
    }

    #[test]
    fn validation() {
        let mut c = Config {
            accounts: vec![account("a"), account("a")],
            ..Config::default()
        };
        assert_eq!(c.validate(), vec!["duplicate account id `a`".to_string()]);

        let mut bad = account("b");
        bad.imap = server("  ", 0);
        bad.smtp.port = 0;
        c.accounts = vec![bad];
        let p = c.validate();
        assert_eq!(p.len(), 3, "{p:?}");
        assert!(p.iter().any(|m| m.contains("imap host is empty")));
        assert!(p.iter().any(|m| m.contains("imap port")));
        assert!(p.iter().any(|m| m.contains("smtp port")));

        let mut bad = account("c");
        bad.smtp.host.clear();
        c.accounts = vec![bad];
        assert_eq!(c.validate().len(), 1);
    }
}
