//! Server autodiscovery: which IMAP/SMTP servers, ports and auth kinds belong to an
//! e-mail address.
//!
//! Order (DESIGN.md §1.2, moved here from `tailbox-sync` in M3):
//!
//! 1. the built-in provider table ([`builtin`]),
//! 2. the domain's own autoconfig file, then Mozilla's ISPDB ([`autoconfig`]),
//! 3. common hostname guesses ([`guess`]), which the setup flow must verify,
//! 4. manual entry (the caller builds a [`DiscoveredConfig`] with [`DiscoverySource::Manual`]).
//!
//! All HTTP goes through the [`HttpClient`] port, so tests feed XML fixtures.

pub mod autoconfig;
pub mod builtin;
pub mod guess;

use crate::http::{HttpClient, get_text};
use std::sync::Arc;
use tailbox_core::{AuthKind, PortError, PortResult, ServerCfg};

/// Where a [`DiscoveredConfig`] came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoverySource {
    /// Tailbox's built-in provider table.
    Builtin,
    /// An autoconfig document (the domain's own, or Mozilla's ISPDB) at this URL.
    Autoconfig(String),
    /// A guess from common host names; unverified until a connection test succeeds.
    Guess,
    /// Entered by the user.
    Manual,
}

/// Server settings for one address, ready to become a core `Account`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredConfig {
    /// Provider name for display ("Gmail", "cyberFolks"), when known.
    pub provider: Option<String>,
    /// Incoming server.
    pub imap: ServerCfg,
    /// Outgoing server.
    pub smtp: ServerCfg,
    /// Login name for both servers (usually the full address).
    pub username: String,
    /// Supported auth kinds, preferred first. Never empty.
    pub auth: Vec<AuthKind>,
    /// Where these settings came from.
    pub source: DiscoverySource,
    /// A hint for the user, e.g. "needs an app password".
    pub note: Option<String>,
}

impl DiscoveredConfig {
    /// True for guesses: the settings are plausible but untested.
    pub fn needs_verification(&self) -> bool {
        self.source == DiscoverySource::Guess
    }
}

/// The domain part of an address, lower-cased; `None` when `email` is not `local@domain`.
pub fn domain_of(email: &str) -> Option<String> {
    let (local, domain) = email.trim().rsplit_once('@')?;
    if local.is_empty() || domain.is_empty() || !domain.contains('.') {
        return None;
    }
    Some(domain.to_ascii_lowercase())
}

/// Runs the discovery chain.
#[derive(Clone)]
pub struct Discovery {
    http: Arc<dyn HttpClient>,
}

impl std::fmt::Debug for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discovery").finish_non_exhaustive()
    }
}

impl Discovery {
    /// Discovery using `http` for autoconfig lookups.
    pub fn new(http: Arc<dyn HttpClient>) -> Self {
        Self { http }
    }

    /// Candidate settings for `email`, best first. Stops at the first step that finds
    /// something; returns guesses (see [`DiscoveredConfig::needs_verification`]) when
    /// nothing authoritative is found, and an empty list never.
    pub async fn discover(&self, email: &str) -> PortResult<Vec<DiscoveredConfig>> {
        let domain = domain_of(email)
            .ok_or_else(|| PortError::Permanent(format!("not an e-mail address: {email}")))?;
        if let Some(cfg) = builtin::lookup(email) {
            return Ok(vec![cfg]);
        }
        for url in autoconfig::urls(email.trim(), &domain) {
            match get_text(self.http.as_ref(), &url).await {
                Ok(Some(xml)) => match autoconfig::parse(&xml, email, &url) {
                    Ok(found) if !found.is_empty() => return Ok(found),
                    Ok(_) => tracing::debug!(%url, "autoconfig has no usable TLS IMAP/SMTP pair"),
                    Err(e) => tracing::debug!(%url, error = %e, "autoconfig document rejected"),
                },
                Ok(None) => tracing::debug!(%url, "no autoconfig published"),
                Err(e) => tracing::debug!(%url, error = %e, "autoconfig lookup failed"),
            }
        }
        Ok(guess::guesses(email))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;
    use tailbox_core::Security;

    const ISP: &str = include_str!("../../tests/fixtures/autoconfig/isp.xml");
    const OWN: &str = "https://autoconfig.example-isp.test/mail/config-v1.1.xml?emailaddress=anna%40example-isp.test";
    const WELL_KNOWN: &str = "https://example-isp.test/.well-known/autoconfig/mail/config-v1.1.xml";
    const ISPDB: &str = "https://autoconfig.thunderbird.net/v1.1/example-isp.test";
    const EMAIL: &str = "anna@example-isp.test";

    fn discovery(http: &FakeHttp) -> Discovery {
        Discovery::new(Arc::new(http.clone()))
    }

    #[test]
    fn domain_parsing() {
        assert_eq!(domain_of(" A@Example.ORG ").as_deref(), Some("example.org"));
        for bad in ["", "a", "@b.com", "a@", "a@localhost"] {
            assert_eq!(domain_of(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn invalid_address_is_permanent_error() {
        let http = FakeHttp::new();
        let err = discovery(&http)
            .discover("nope")
            .await
            .expect_err("invalid");
        assert!(matches!(err, PortError::Permanent(_)));
        assert_eq!(http.requests(), vec![]);
        assert!(format!("{:?}", discovery(&http)).contains("Discovery"));
    }

    #[tokio::test]
    async fn builtin_short_circuits_without_http() {
        let http = FakeHttp::new();
        let found = discovery(&http).discover("me@gmail.com").await.expect("ok");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].source, DiscoverySource::Builtin);
        assert_eq!(http.requests(), vec![]);
    }

    #[tokio::test]
    async fn autoconfig_from_domains_own_url() {
        let http = FakeHttp::new();
        http.on_get(OWN, 200, ISP);
        let found = discovery(&http).discover(EMAIL).await.expect("ok");
        assert_eq!(
            found[0].source,
            DiscoverySource::Autoconfig(OWN.to_string())
        );
        assert_eq!(found[0].imap.host, "imap.example-isp.test");
        assert_eq!(http.requests().len(), 1);
    }

    #[tokio::test]
    async fn falls_through_to_ispdb_after_404s() {
        let http = FakeHttp::new();
        http.on_get(ISPDB, 200, ISP);
        let found = discovery(&http).discover(EMAIL).await.expect("ok");
        assert_eq!(
            found[0].source,
            DiscoverySource::Autoconfig(ISPDB.to_string())
        );
        let urls: Vec<_> = http.requests().into_iter().map(|r| r.url).collect();
        assert_eq!(urls, vec![OWN, WELL_KNOWN, ISPDB]);
    }

    #[tokio::test]
    async fn network_error_does_not_abort() {
        let http = FakeHttp::new();
        http.on_get(WELL_KNOWN, 200, ISP);
        http.probe().fail_next(PortError::Offline("down".into()));
        let found = discovery(&http).discover(EMAIL).await.expect("ok");
        assert_eq!(
            found[0].source,
            DiscoverySource::Autoconfig(WELL_KNOWN.to_string())
        );
    }

    #[tokio::test]
    async fn bad_documents_are_skipped() {
        let http = FakeHttp::new();
        http.on_get(OWN, 200, "<clientConfig");
        http.on_get(
            WELL_KNOWN,
            200,
            include_str!("../../tests/fixtures/autoconfig/plain_only.xml"),
        );
        http.on_get(ISPDB, 200, ISP);
        let found = discovery(&http).discover(EMAIL).await.expect("ok");
        assert_eq!(
            found[0].source,
            DiscoverySource::Autoconfig(ISPDB.to_string())
        );
    }

    #[tokio::test]
    async fn everything_failing_falls_back_to_guesses() {
        let http = FakeHttp::new();
        http.probe().set_offline(true);
        let found = discovery(&http).discover(EMAIL).await.expect("ok");
        assert_eq!(found.len(), 6);
        assert!(found.iter().all(DiscoveredConfig::needs_verification));
        assert_eq!(found[0].imap.host, "imap.example-isp.test");
        assert_eq!(found[0].smtp.security, Security::Tls);

        let http = FakeHttp::new();
        let found = discovery(&http).discover(EMAIL).await.expect("ok");
        assert_eq!(found.len(), 6);
        assert_eq!(http.requests().len(), 3);
    }
}
