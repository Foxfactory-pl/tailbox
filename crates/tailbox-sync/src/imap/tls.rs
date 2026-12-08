//! TCP, TLS and the production [`TlsImapConnector`]. Deliberately thin: everything that can be
//! tested without a network lives in `auth.rs` and `session.rs`.

use super::auth::{connect_over, negotiate_starttls, read_greeting};
use super::error::map_io_error;
use super::session::ImapSession;
use crate::connect::{IdleSession, ImapConnector};
use crate::time;
use async_imap::Client;
use async_trait::async_trait;
use rustls::ClientConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls_platform_verifier::Verifier;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tailbox_core::{AuthProvider, ImapPort, PortError, PortResult, Security, ServerCfg};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Budget for TCP connect, TLS handshake, greeting and authentication together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// Parse every certificate of a PEM bundle, e.g. a private test CA for
/// [`TlsImapConnector::with_extra_roots`].
///
/// Fails with [`PortError::Permanent`] on malformed PEM or when the input holds no certificate.
pub fn certs_from_pem(pem: &[u8]) -> PortResult<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PortError::Permanent(format!("invalid PEM certificate: {e}")))?;
    if certs.is_empty() {
        return Err(PortError::Permanent(
            "no certificate found in PEM data".into(),
        ));
    }
    Ok(certs)
}

/// A rustls connector that verifies with the platform's trust store plus `extra_roots`.
fn build_connector(extra_roots: &[CertificateDer<'static>]) -> PortResult<TlsConnector> {
    let tls_err = |e: rustls::Error| PortError::Permanent(format!("TLS setup failed: {e}"));
    // Deprecated only for lacking post-quantum key exchange; the project pins the ring
    // provider (DESIGN.md section 3) and rustls has no PQ-capable ring provider.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Verifier::new_with_extra_roots(extra_roots.iter().cloned(), provider.clone())
        .map_err(tls_err)?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(tls_err)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// Opens TLS-secured IMAP sessions for one account.
///
/// Implicit TLS ([`Security::Tls`]) or `STARTTLS` ([`Security::StartTls`]); plaintext sessions
/// are never used. Certificates are verified against the system trust store (via
/// `rustls-platform-verifier`) plus any roots added with
/// [`TlsImapConnector::with_extra_roots`]. Credentials come from the [`AuthProvider`] on every
/// connect; a rejected login invalidates them so the next attempt refreshes `OAuth2` tokens.
pub struct TlsImapConnector {
    server: ServerCfg,
    auth: Arc<dyn AuthProvider>,
    extra_roots: Vec<CertificateDer<'static>>,
    tls: OnceLock<TlsConnector>,
}

impl fmt::Debug for TlsImapConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsImapConnector")
            .field("host", &self.server.host)
            .field("port", &self.server.port)
            .field("security", &self.server.security)
            .finish_non_exhaustive()
    }
}

impl TlsImapConnector {
    /// A connector for `server` that authenticates through `auth`.
    pub fn new(server: ServerCfg, auth: Arc<dyn AuthProvider>) -> Self {
        Self {
            server,
            auth,
            extra_roots: Vec::new(),
            tls: OnceLock::new(),
        }
    }

    /// Also trust `roots` (DER certificates, e.g. from [`certs_from_pem`]) in addition to the
    /// platform trust store. Meant for integration tests against a server with a private CA.
    #[must_use]
    pub fn with_extra_roots(mut self, roots: Vec<CertificateDer<'static>>) -> Self {
        self.extra_roots = roots;
        self.tls = OnceLock::new();
        self
    }

    fn tls_connector(&self) -> PortResult<TlsConnector> {
        if let Some(c) = self.tls.get() {
            return Ok(c.clone());
        }
        let c = build_connector(&self.extra_roots)?;
        Ok(self.tls.get_or_init(|| c).clone())
    }

    async fn handshake(&self, tcp: TcpStream) -> PortResult<TlsStream<TcpStream>> {
        let name = ServerName::try_from(self.server.host.clone()).map_err(|e| {
            PortError::Permanent(format!("invalid server name {:?}: {e}", self.server.host))
        })?;
        self.tls_connector()?
            .connect(name, tcp)
            .await
            .map_err(|e| map_io_error(&e))
    }

    async fn open_inner(&self) -> PortResult<ImapSession<TlsStream<TcpStream>>> {
        let tcp = TcpStream::connect((self.server.host.as_str(), self.server.port))
            .await
            .map_err(|e| map_io_error(&e))?;
        // Best effort: only affects latency.
        let _ = tcp.set_nodelay(true);
        let (tls, greeted) = match self.server.security {
            Security::Tls => (self.handshake(tcp).await?, false),
            Security::StartTls => {
                let mut tcp = tcp;
                negotiate_starttls(&mut tcp).await?;
                (self.handshake(tcp).await?, true)
            }
        };
        let mut client = Client::new(tls);
        if !greeted {
            read_greeting(&mut client).await?;
        }
        connect_over(client, self.auth.as_ref()).await
    }

    async fn open(&self) -> PortResult<ImapSession<TlsStream<TcpStream>>> {
        time::timeout(CONNECT_TIMEOUT, Box::pin(self.open_inner()))
            .await
            .unwrap_or_else(|| Err(PortError::Offline("connecting timed out".into())))
    }
}

#[async_trait]
impl ImapConnector for TlsImapConnector {
    async fn connect(&self) -> PortResult<Arc<dyn ImapPort>> {
        Ok(Arc::new(Box::pin(self.open()).await?))
    }

    async fn connect_idle(&self, path: &str) -> PortResult<Box<dyn IdleSession>> {
        Ok(Box::new(
            Box::pin(self.open()).await?.into_idle(path).await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::TEST_CA;
    use super::*;

    struct NoAuth;

    #[async_trait]
    impl AuthProvider for NoAuth {
        async fn credentials(&self) -> PortResult<tailbox_core::Credentials> {
            Err(PortError::Auth("none".into()))
        }
        async fn invalidate(&self) {}
    }

    #[test]
    fn tls_config_is_built_once_and_accepts_extra_roots() {
        let server = ServerCfg {
            host: "imap.example.com".into(),
            port: 993,
            security: Security::Tls,
        };
        let c = TlsImapConnector::new(server, Arc::new(NoAuth))
            .with_extra_roots(certs_from_pem(TEST_CA.as_bytes()).unwrap());
        c.tls_connector().expect("first build");
        assert!(c.tls.get().is_some());
        c.tls_connector().expect("cached");
        // replacing the roots drops the cached connector
        let c = c.with_extra_roots(Vec::new());
        assert!(c.tls.get().is_none());
    }
}
