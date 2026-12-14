//! SMTP adapter: [`LettreSmtp`] implements [`SmtpPort`] on top of `lettre`'s async transport.
//!
//! Every [`send`](SmtpPort::send) obtains fresh credentials from the [`AuthProvider`], builds a
//! transport for the configured server and submits the raw message. Plaintext is never used
//! (DESIGN.md §6): `Security::Tls` is implicit TLS, `Security::StartTls` requires the upgrade
//! and fails when the server cannot do it.
//!
//! The logic is split into small pure functions that are unit tested without any IO:
//! [`transport_params`] (server + credentials to transport settings), [`to_lettre_envelope`]
//! (address validation) and [`classify`] (lettre failures to [`PortError`]). The remaining IO
//! glue is exercised against a scripted in-process server bound to `127.0.0.1:0`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use lettre::address::{Address, Envelope as LettreEnvelope};
use lettre::transport::smtp::Error as SmtpError;
use lettre::transport::smtp::authentication::{Credentials as LettreCredentials, Mechanism};
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use tailbox_core::{
    AuthProvider, Credentials, Envelope, PortError, PortResult, Security, ServerCfg, SmtpPort,
};

/// Connect timeout configured on the lettre transport (lettre applies it to connecting only).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Base budget for one whole send (connect, TLS, auth, data), since lettre's async transport
/// has no read timeout of its own and a stalled server would otherwise hang forever. A send
/// gets more time for a large message, see [`send_budget`].
const SEND_TIMEOUT: Duration = Duration::from_secs(180);

/// Upload rate the send budget assumes (50 KB/s, a slow home uplink).
const ASSUMED_UPLOAD_BYTES_PER_SEC: u64 = 50_000;

/// Longest a single send may take, however large the message.
const MAX_SEND_BUDGET: Duration = Duration::from_mins(30);

/// Time allowed for sending `len` bytes: [`SEND_TIMEOUT`] plus the time the data needs at
/// [`ASSUMED_UPLOAD_BYTES_PER_SEC`], capped at [`MAX_SEND_BUDGET`]. A fixed budget made big
/// attachments time out and be retried (and possibly delivered twice) forever.
fn send_budget(len: usize) -> Duration {
    let ms = u64::try_from(len).unwrap_or(u64::MAX) / (ASSUMED_UPLOAD_BYTES_PER_SEC / 1000);
    (SEND_TIMEOUT + Duration::from_millis(ms)).min(MAX_SEND_BUDGET)
}

/// How the connection to the server is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wire {
    /// TLS from the first byte (port 465 style).
    ImplicitTls,
    /// Plaintext greeting, then a mandatory `STARTTLS` upgrade; fails if unsupported.
    StartTlsRequired,
    /// Plaintext. Exists only in unit tests against a loopback server.
    #[cfg(test)]
    Plain,
}

/// Everything needed to configure one lettre transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportParams {
    /// Server host name (also the TLS certificate name).
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Connection security.
    pub wire: Wire,
    /// Authentication mechanisms to try, in order.
    pub mechanisms: Vec<Mechanism>,
    /// Authentication identity.
    pub user: String,
    /// Password or `OAuth2` access token.
    pub secret: String,
}

/// Choose the transport settings for `server` and `creds`.
///
/// Passwords use PLAIN then LOGIN; `OAuth2` uses XOAUTH2 with the access token as the secret.
pub fn transport_params(server: &ServerCfg, creds: &Credentials) -> TransportParams {
    let wire = match server.security {
        Security::Tls => Wire::ImplicitTls,
        Security::StartTls => Wire::StartTlsRequired,
    };
    let (user, secret, mechanisms) = match creds {
        Credentials::Password { user, password } => (
            user.clone(),
            password.expose().to_owned(),
            vec![Mechanism::Plain, Mechanism::Login],
        ),
        Credentials::OAuth2 { user, access_token } => (
            user.clone(),
            access_token.expose().to_owned(),
            vec![Mechanism::Xoauth2],
        ),
    };
    TransportParams {
        host: server.host.clone(),
        port: server.port,
        wire,
        mechanisms,
        user,
        secret,
    }
}

/// Convert our envelope into lettre's, validating every address.
///
/// # Errors
/// [`PortError::Permanent`] for an invalid address or an empty recipient list.
pub fn to_lettre_envelope(envelope: &Envelope) -> PortResult<LettreEnvelope> {
    let parse = |s: &str| {
        s.parse::<Address>()
            .map_err(|e| PortError::Permanent(format!("invalid address {s:?}: {e}")))
    };
    let from = parse(&envelope.from)?;
    let to = envelope
        .recipients
        .iter()
        .map(|r| parse(r))
        .collect::<PortResult<Vec<_>>>()?;
    LettreEnvelope::new(Some(from), to)
        .map_err(|e| PortError::Permanent(format!("invalid envelope: {e}")))
}

/// What went wrong, reduced to what the classifier needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The operation timed out.
    Timeout,
    /// TLS handshake or certificate failure.
    Tls,
    /// Local protocol or configuration problem (no STARTTLS, no usable mechanism, ...).
    Client,
    /// The server answered with this negative reply code.
    Reply(u16),
    /// Connection, IO or malformed-reply failure.
    Link,
}

/// Reduce a lettre error to a [`Failure`].
fn describe(err: &SmtpError) -> Failure {
    if let Some(code) = err.status() {
        Failure::Reply(u16::from(code))
    } else if err.is_timeout() {
        Failure::Timeout
    } else if err.is_tls() {
        Failure::Tls
    } else if err.is_client() {
        Failure::Client
    } else {
        Failure::Link
    }
}

/// Map a [`Failure`] to a [`PortError`]; `detail` is the human readable message.
///
/// Timeouts and link failures are [`PortError::Offline`], 4xx replies
/// [`PortError::Transient`], 530/534/535 [`PortError::Auth`], every other permanent
/// reply, TLS and client-side errors [`PortError::Permanent`].
pub fn classify(failure: Failure, detail: &str) -> PortError {
    let msg = detail.to_owned();
    match failure {
        Failure::Timeout | Failure::Link => PortError::Offline(msg),
        Failure::Reply(400..=499) => PortError::Transient(msg),
        Failure::Reply(530 | 534 | 535) => PortError::Auth(msg),
        Failure::Reply(_) | Failure::Tls | Failure::Client => PortError::Permanent(msg),
    }
}

/// Map a lettre error to a [`PortError`].
pub fn map_error(err: &SmtpError) -> PortError {
    classify(describe(err), &err.to_string())
}

/// Build the lettre transport for `params`.
///
/// # Errors
/// [`PortError::Permanent`] when TLS parameters cannot be created for the host.
fn build_transport(
    params: &TransportParams,
    timeout: Duration,
    roots: &[Certificate],
) -> PortResult<AsyncSmtpTransport<Tokio1Executor>> {
    let tls = match params.wire {
        Wire::ImplicitTls => Tls::Wrapper(tls_params(&params.host, roots)?),
        Wire::StartTlsRequired => Tls::Required(tls_params(&params.host, roots)?),
        #[cfg(test)]
        Wire::Plain => Tls::None,
    };
    Ok(
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(params.host.as_str())
            .port(params.port)
            .tls(tls)
            .timeout(Some(timeout))
            .credentials(LettreCredentials::new(
                params.user.clone(),
                params.secret.clone(),
            ))
            .authentication(params.mechanisms.clone())
            .build(),
    )
}

/// TLS parameters: the platform verifier plus any extra trusted roots.
fn tls_params(host: &str, roots: &[Certificate]) -> PortResult<TlsParameters> {
    let mut builder = TlsParameters::builder(host.to_owned());
    // Unit tests never finish a TLS handshake; skipping the system store keeps them fast
    // (loading it takes ~50 ms, the per-test budget). Production always uses the platform
    // verifier; the integration tests exercise it.
    #[cfg(test)]
    {
        builder =
            builder.certificate_store(lettre::transport::smtp::client::CertificateStore::None);
    }
    for root in roots {
        builder = builder.add_root_certificate(root.clone());
    }
    builder
        .build()
        .map_err(|e| PortError::Permanent(format!("TLS setup for {host:?} failed: {e}")))
}

/// [`SmtpPort`] implementation backed by `lettre`.
pub struct LettreSmtp {
    server: ServerCfg,
    auth: Arc<dyn AuthProvider>,
    extra_roots: Vec<Certificate>,
    #[cfg(test)]
    plain: bool,
}

impl std::fmt::Debug for LettreSmtp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LettreSmtp")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl LettreSmtp {
    /// Create an adapter for `server`, taking credentials from `auth` on every send.
    pub fn new(server: ServerCfg, auth: Arc<dyn AuthProvider>) -> Self {
        Self {
            server,
            auth,
            extra_roots: Vec::new(),
            #[cfg(test)]
            plain: false,
        }
    }

    /// Additionally trust the PEM encoded certificate(s) in `pem` as roots (for example a
    /// private test CA). The platform verifier stays in use for everything else.
    ///
    /// # Errors
    /// [`PortError::Permanent`] when `pem` holds no valid certificate.
    pub fn with_extra_root_pem(mut self, pem: impl AsRef<[u8]>) -> PortResult<Self> {
        let cert = Certificate::from_pem(pem.as_ref())
            .map_err(|e| PortError::Permanent(format!("invalid root certificate: {e}")))?;
        self.extra_roots.push(cert);
        Ok(self)
    }

    fn params(&self, creds: &Credentials) -> TransportParams {
        #[allow(unused_mut)]
        let mut params = transport_params(&self.server, creds);
        #[cfg(test)]
        if self.plain {
            params.wire = Wire::Plain;
        }
        params
    }

    /// Connect, authenticate and disconnect without sending anything: the connection test of
    /// the account setup. Errors map like [`SmtpPort::send`]'s (a rejected login is
    /// [`PortError::Auth`] and invalidates the credentials).
    pub async fn check(&self) -> PortResult<()> {
        let creds = self.auth.credentials().await?;
        let transport = build_transport(&self.params(&creds), COMMAND_TIMEOUT, &self.extra_roots)?;
        let tested = crate::time::timeout(SEND_TIMEOUT, transport.test_connection()).await;
        match tested {
            None => Err(classify(Failure::Timeout, "SMTP connection test timed out")),
            Some(Ok(true)) => Ok(()),
            Some(Ok(false)) => Err(PortError::Offline(
                "the SMTP server closed the connection".into(),
            )),
            Some(Err(e)) => {
                let mapped = map_error(&e);
                if matches!(mapped, PortError::Auth(_)) {
                    self.auth.invalidate().await;
                }
                Err(mapped)
            }
        }
    }
}

#[async_trait]
impl SmtpPort for LettreSmtp {
    async fn send(&self, envelope: &Envelope, raw: &[u8]) -> PortResult<()> {
        let lettre_envelope = to_lettre_envelope(envelope)?;
        let creds = self.auth.credentials().await?;
        let transport = build_transport(&self.params(&creds), COMMAND_TIMEOUT, &self.extra_roots)?;
        let sent = crate::time::timeout(
            send_budget(raw.len()),
            transport.send_raw(&lettre_envelope, raw),
        )
        .await;
        match sent.ok_or(()) {
            Err(()) => Err(classify(Failure::Timeout, "SMTP send timed out")),
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => {
                let mapped = map_error(&e);
                if matches!(mapped, PortError::Auth(_)) {
                    self.auth.invalidate().await;
                }
                Err(mapped)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tailbox_core::Secret;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;

    /// Throwaway self-signed CA certificate (no private key is kept).
    const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBizCCATGgAwIBAgIUW9LoKAVZGr44MVng8D1ErZC6wPUwCgYIKoZIzj0EAwIw
GjEYMBYGA1UEAwwPdGFpbGJveCB0ZXN0IGNhMCAXDTI2MTIwODA3MzUzOFoYDzIx
MjYxMTE0MDczNTM4WjAaMRgwFgYDVQQDDA90YWlsYm94IHRlc3QgY2EwWTATBgcq
hkjOPQIBBggqhkjOPQMBBwNCAARV3v20OcfAE597TNODEenE2vAVDWD3DpEAeQZj
+PmuShp9P9Yyl4zPkNppHjGHhHG2GfgVleJbW7Xd6gUu640+o1MwUTAdBgNVHQ4E
FgQU3WaAXifd0Co7EpfSGswW4n56+gQwHwYDVR0jBBgwFoAU3WaAXifd0Co7EpfS
GswW4n56+gQwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNIADBFAiBVhHPi
yAYWQAucX8QHQlqPVc9swfR1/mD7DYF0q1vm0AIhAMCHmLz2uoYu3qhboYyoa2zs
KnXH+nyPoTDrkaihJs93
-----END CERTIFICATE-----
";

    #[test]
    fn send_budget_grows_with_the_message_and_is_capped() {
        assert_eq!(send_budget(0), SEND_TIMEOUT);
        // 25 MB at 50 KB/s needs 500 s on top of the base.
        assert_eq!(
            send_budget(25_000_000),
            SEND_TIMEOUT + Duration::from_secs(500)
        );
        assert_eq!(send_budget(usize::MAX), MAX_SEND_BUDGET);
    }

    fn server(security: Security) -> ServerCfg {
        ServerCfg {
            host: "smtp.example.com".into(),
            port: 465,
            security,
        }
    }

    fn password() -> Credentials {
        Credentials::Password {
            user: "me@example.com".into(),
            password: Secret::new("hunter2"),
        }
    }

    fn oauth() -> Credentials {
        Credentials::OAuth2 {
            user: "me@example.com".into(),
            access_token: Secret::new("tok"),
        }
    }

    fn envelope() -> Envelope {
        Envelope {
            from: "me@example.com".into(),
            recipients: vec!["a@example.org".into(), "b@example.org".into()],
        }
    }

    #[test]
    fn params_password_tls() {
        let p = transport_params(&server(Security::Tls), &password());
        assert_eq!(p.wire, Wire::ImplicitTls);
        assert_eq!(p.mechanisms, vec![Mechanism::Plain, Mechanism::Login]);
        assert_eq!((p.host.as_str(), p.port), ("smtp.example.com", 465));
        assert_eq!(
            (p.user.as_str(), p.secret.as_str()),
            ("me@example.com", "hunter2")
        );
    }

    #[test]
    fn params_oauth_starttls() {
        let p = transport_params(&server(Security::StartTls), &oauth());
        assert_eq!(p.wire, Wire::StartTlsRequired);
        assert_eq!(p.mechanisms, vec![Mechanism::Xoauth2]);
        assert_eq!(p.secret, "tok");
    }

    #[test]
    fn envelope_valid() {
        let e = to_lettre_envelope(&envelope()).unwrap();
        assert_eq!(e.from().unwrap().to_string(), "me@example.com");
        assert_eq!(e.to().len(), 2);
    }

    #[test]
    fn envelope_invalid_addresses_are_permanent() {
        let mut bad_from = envelope();
        bad_from.from = "not an address".into();
        let mut bad_rcpt = envelope();
        bad_rcpt.recipients.push("nope".into());
        let mut none = envelope();
        none.recipients.clear();
        for e in [bad_from, bad_rcpt, none] {
            assert!(matches!(
                to_lettre_envelope(&e),
                Err(PortError::Permanent(_))
            ));
        }
    }

    #[test]
    fn classification_table() {
        let c = |f| classify(f, "x");
        assert!(matches!(c(Failure::Timeout), PortError::Offline(_)));
        assert!(matches!(c(Failure::Link), PortError::Offline(_)));
        assert!(matches!(c(Failure::Reply(421)), PortError::Transient(_)));
        assert!(matches!(c(Failure::Reply(454)), PortError::Transient(_)));
        assert!(matches!(c(Failure::Reply(499)), PortError::Transient(_)));
        for code in [530, 534, 535] {
            assert!(matches!(c(Failure::Reply(code)), PortError::Auth(_)));
        }
        for code in [500, 550, 554, 599] {
            assert!(matches!(c(Failure::Reply(code)), PortError::Permanent(_)));
        }
        assert!(matches!(c(Failure::Tls), PortError::Permanent(_)));
        assert!(matches!(c(Failure::Client), PortError::Permanent(_)));
        assert_eq!(c(Failure::Link), PortError::Offline("x".into()));
    }

    // ------------------------------------------------------ scripted server --

    /// Behaviour of the scripted server: reply lines for the interesting commands.
    #[derive(Clone)]
    struct Script {
        ehlo_auth: &'static str,
        auth_reply: &'static str,
        mail_reply: &'static str,
        rcpt_reply: &'static str,
        data_reply: &'static str,
        silent: bool,
    }

    impl Default for Script {
        fn default() -> Self {
            Self {
                ehlo_auth: "AUTH PLAIN LOGIN XOAUTH2",
                auth_reply: "235 ok",
                mail_reply: "250 ok",
                rcpt_reply: "250 ok",
                data_reply: "250 queued",
                silent: false,
            }
        }
    }

    type Log = Arc<Mutex<Vec<String>>>;

    async fn say(w: &mut (impl AsyncWriteExt + Unpin), line: &str) {
        w.write_all(format!("{line}\r\n").as_bytes()).await.unwrap();
    }

    async fn serve(listener: TcpListener, script: Script, log: Log) {
        let (stream, _) = listener.accept().await.unwrap();
        if script.silent {
            std::future::pending::<()>().await;
        }
        let (r, mut w) = stream.into_split();
        let mut r = BufReader::new(r);
        say(&mut w, "220 test ESMTP").await;
        let mut line = String::new();
        loop {
            line.clear();
            if r.read_line(&mut line).await.unwrap() == 0 {
                return;
            }
            let cmd = line.trim_end().to_owned();
            log.lock().unwrap().push(cmd.clone());
            let upper = cmd.to_ascii_uppercase();
            if upper.starts_with("EHLO") {
                say(&mut w, "250-test").await;
                say(&mut w, &format!("250 {}", script.ehlo_auth)).await;
            } else if upper == "AUTH LOGIN" {
                say(&mut w, "334 VXNlcm5hbWU6").await;
                line.clear();
                r.read_line(&mut line).await.unwrap();
                say(&mut w, "334 UGFzc3dvcmQ6").await;
                line.clear();
                r.read_line(&mut line).await.unwrap();
                say(&mut w, script.auth_reply).await;
            } else if upper.starts_with("AUTH") {
                say(&mut w, script.auth_reply).await;
            } else if upper.starts_with("MAIL") {
                say(&mut w, script.mail_reply).await;
            } else if upper.starts_with("RCPT") {
                say(&mut w, script.rcpt_reply).await;
            } else if upper == "DATA" {
                say(&mut w, "354 go").await;
                let mut body = String::new();
                loop {
                    line.clear();
                    r.read_line(&mut line).await.unwrap();
                    if line == ".\r\n" {
                        break;
                    }
                    body.push_str(&line);
                }
                log.lock()
                    .unwrap()
                    .push(format!("BODY {}", body.trim_end()));
                say(&mut w, script.data_reply).await;
            } else if upper == "QUIT" {
                say(&mut w, "221 bye").await;
                return;
            } else {
                say(&mut w, "250 ok").await;
            }
        }
    }

    struct FakeAuth {
        creds: PortResult<Credentials>,
        invalidated: AtomicUsize,
    }

    impl FakeAuth {
        fn new(creds: Credentials) -> Arc<Self> {
            Arc::new(Self {
                creds: Ok(creds),
                invalidated: AtomicUsize::new(0),
            })
        }
    }

    #[async_trait]
    impl AuthProvider for FakeAuth {
        async fn credentials(&self) -> PortResult<Credentials> {
            self.creds.clone()
        }
        async fn invalidate(&self) {
            self.invalidated.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Harness {
        smtp: LettreSmtp,
        auth: Arc<FakeAuth>,
        log: Log,
    }

    async fn harness(script: Script, creds: Credentials, security: Security) -> Harness {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Log::default();
        tokio::spawn(serve(listener, script, log.clone()));
        let auth = FakeAuth::new(creds);
        let mut smtp = LettreSmtp::new(
            ServerCfg {
                host: "127.0.0.1".into(),
                port,
                security,
            },
            auth.clone(),
        );
        smtp.plain = true;
        Harness { smtp, auth, log }
    }

    async fn send(h: &Harness) -> PortResult<()> {
        h.smtp
            .send(&envelope(), b"Subject: hi\r\n\r\nbody\r\n")
            .await
    }

    #[tokio::test]
    async fn send_success_password() {
        let h = harness(Script::default(), password(), Security::Tls).await;
        send(&h).await.unwrap();
        let log = h.log.lock().unwrap().join("|");
        assert!(log.contains("AUTH PLAIN"), "{log}");
        assert!(log.contains("MAIL FROM:<me@example.com>"), "{log}");
        assert!(log.contains("RCPT TO:<b@example.org>"), "{log}");
        assert!(log.contains("BODY Subject: hi"), "{log}");
        assert_eq!(h.auth.invalidated.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn send_success_oauth() {
        let h = harness(Script::default(), oauth(), Security::Tls).await;
        send(&h).await.unwrap();
        assert!(
            h.log
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.starts_with("AUTH XOAUTH2"))
        );
    }

    #[tokio::test]
    async fn login_fallback_when_plain_not_offered() {
        let script = Script {
            ehlo_auth: "AUTH LOGIN",
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        send(&h).await.unwrap();
        assert!(h.log.lock().unwrap().iter().any(|l| l == "AUTH LOGIN"));
    }

    #[tokio::test]
    async fn auth_failure_invalidates_and_maps_to_auth() {
        let script = Script {
            auth_reply: "535 5.7.8 bad credentials",
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        assert!(matches!(send(&h).await, Err(PortError::Auth(_))));
        assert_eq!(h.auth.invalidated.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn check_authenticates_without_sending() {
        let h = harness(Script::default(), password(), Security::Tls).await;
        h.smtp.check().await.unwrap();
        let log = h.log.lock().unwrap().join("|");
        assert!(log.contains("AUTH PLAIN") && log.contains("NOOP"), "{log}");
        assert!(!log.contains("MAIL"), "{log}");
    }

    #[tokio::test]
    async fn check_maps_a_rejected_login_to_auth() {
        let script = Script {
            auth_reply: "535 5.7.8 bad credentials",
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        assert!(matches!(h.smtp.check().await, Err(PortError::Auth(_))));
        assert_eq!(h.auth.invalidated.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn check_of_a_silent_server_times_out() {
        let script = Script {
            silent: true,
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        assert!(matches!(h.smtp.check().await, Err(PortError::Offline(_))));
    }

    #[tokio::test]
    async fn check_passes_credential_errors_through() {
        let auth = Arc::new(FakeAuth {
            creds: Err(PortError::Auth("no token".into())),
            invalidated: AtomicUsize::new(0),
        });
        let smtp = LettreSmtp::new(server(Security::Tls), auth);
        assert_eq!(smtp.check().await, Err(PortError::Auth("no token".into())));
    }

    #[tokio::test]
    async fn transient_reply_maps_to_transient() {
        let script = Script {
            mail_reply: "451 try later",
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        assert!(matches!(send(&h).await, Err(PortError::Transient(_))));
        assert_eq!(h.auth.invalidated.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn permanent_reply_maps_to_permanent() {
        let script = Script {
            data_reply: "554 rejected as spam",
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        assert!(matches!(send(&h).await, Err(PortError::Permanent(_))));
    }

    #[tokio::test]
    async fn all_recipients_rejected_is_permanent() {
        let script = Script {
            rcpt_reply: "550 no such user",
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        assert!(matches!(send(&h).await, Err(PortError::Permanent(_))));
    }

    #[tokio::test]
    async fn refused_connection_is_offline() {
        let auth = FakeAuth::new(password());
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let mut smtp = LettreSmtp::new(
            ServerCfg {
                host: "127.0.0.1".into(),
                port,
                security: Security::Tls,
            },
            auth,
        );
        smtp.plain = true;
        let r = smtp.send(&envelope(), b"x").await;
        assert!(matches!(r, Err(PortError::Offline(_))), "{r:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn silent_server_times_out_as_offline() {
        let script = Script {
            silent: true,
            ..Script::default()
        };
        let h = harness(script, password(), Security::Tls).await;
        let r = send(&h).await;
        assert!(matches!(r, Err(PortError::Offline(_))), "{r:?}");
    }

    #[tokio::test]
    async fn starttls_is_required_never_downgraded() {
        // Server offers no STARTTLS; a StartTls account must fail rather than send plaintext.
        let h = harness(Script::default(), password(), Security::StartTls).await;
        let mut smtp = LettreSmtp::new(h.smtp.server.clone(), h.auth.clone());
        smtp.plain = false;
        let r = smtp.send(&envelope(), b"x").await;
        assert!(matches!(r, Err(PortError::Permanent(_))), "{r:?}");
        let log = h.log.lock().unwrap().join("|");
        assert!(!log.contains("AUTH") && !log.contains("MAIL"), "{log}");
    }

    #[tokio::test]
    async fn invalid_envelope_never_connects() {
        let h = harness(Script::default(), password(), Security::Tls).await;
        let bad = Envelope {
            from: "bad".into(),
            recipients: vec![],
        };
        assert!(matches!(
            h.smtp.send(&bad, b"x").await,
            Err(PortError::Permanent(_))
        ));
        assert!(h.log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn credential_errors_pass_through() {
        let auth = Arc::new(FakeAuth {
            creds: Err(PortError::Auth("no token".into())),
            invalidated: AtomicUsize::new(0),
        });
        let smtp = LettreSmtp::new(server(Security::Tls), auth);
        assert_eq!(
            smtp.send(&envelope(), b"x").await,
            Err(PortError::Auth("no token".into()))
        );
        assert!(format!("{smtp:?}").contains("smtp.example.com"));
    }

    #[test]
    fn extra_root_pem_validation() {
        let mk = || LettreSmtp::new(server(Security::Tls), FakeAuth::new(password()));
        for bad in [
            &b""[..],
            b"garbage",
            b"-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n",
        ] {
            assert!(matches!(
                mk().with_extra_root_pem(bad),
                Err(PortError::Permanent(_))
            ));
        }
        let cert = Certificate::from_pem(TEST_CA_PEM.as_bytes());
        assert!(cert.is_ok(), "{:?}", cert.err());
        let smtp = mk().with_extra_root_pem(TEST_CA_PEM).unwrap();
        assert_eq!(smtp.extra_roots.len(), 1);
        let p = transport_params(&server(Security::Tls), &password());
        assert!(build_transport(&p, COMMAND_TIMEOUT, &smtp.extra_roots).is_ok());
    }

    #[tokio::test]
    async fn production_transports_build() {
        for sec in [Security::Tls, Security::StartTls] {
            let p = transport_params(&server(sec), &password());
            assert!(build_transport(&p, COMMAND_TIMEOUT, &[]).is_ok());
        }
    }
}
