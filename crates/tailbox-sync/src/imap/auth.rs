//! Everything between "connected" and "authenticated" that does not need a real network:
//! the plaintext `STARTTLS` negotiation, the greeting, `LOGIN` / `XOAUTH2` dispatch and the
//! credential refresh policy. All of it is generic over the stream so tests use duplex pipes.

use super::error::{map_auth_error, map_io_error};
use super::session::{ImapSession, ImapStream};
use async_imap::imap_proto::{Response, Status};
use async_imap::{Authenticator, Client, Session};
use tailbox_core::{AuthProvider, Credentials, PortError, PortResult};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Longest server line accepted before `STARTTLS` (the plaintext phase must not buffer unbounded data).
const MAX_LINE: usize = 16 * 1024;

/// The SASL initial response for `XOAUTH2`: `user=<u>\x01auth=Bearer <token>\x01\x01`.
pub(super) fn xoauth2_string(user: &str, token: &str) -> String {
    format!("user={user}\x01auth=Bearer {token}\x01\x01")
}

/// `async_imap` authenticator for `XOAUTH2`.
///
/// The first challenge is answered with the SASL string. A second challenge is the server's
/// JSON error report; the protocol requires an empty answer, after which the server sends the
/// tagged `NO`.
pub(super) struct XOAuth2 {
    initial: String,
    answered: bool,
}

impl XOAuth2 {
    pub(super) fn new(user: &str, token: &str) -> Self {
        Self {
            initial: xoauth2_string(user, token),
            answered: false,
        }
    }
}

impl Authenticator for XOAuth2 {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> String {
        if std::mem::replace(&mut self.answered, true) {
            String::new()
        } else {
            self.initial.clone()
        }
    }
}

/// Log in with `LOGIN` (password) or `AUTHENTICATE XOAUTH2` (`OAuth2`).
pub(super) async fn authenticate<S: ImapStream>(
    client: Client<S>,
    creds: &Credentials,
) -> PortResult<Session<S>> {
    let result = match creds {
        Credentials::Password { user, password } => client.login(user, password.expose()).await,
        Credentials::OAuth2 { user, access_token } => {
            client
                .authenticate("XOAUTH2", XOAuth2::new(user, access_token.expose()))
                .await
        }
    };
    result.map_err(|(e, _client)| map_auth_error(&e))
}

/// Fetch credentials, authenticate and prepare the session. A rejection invalidates the
/// provider's cached credentials so the next attempt refreshes them.
pub(super) async fn connect_over<S: ImapStream>(
    client: Client<S>,
    auth: &dyn AuthProvider,
) -> PortResult<ImapSession<S>> {
    let creds = auth.credentials().await?;
    match ImapSession::from_client(client, &creds).await {
        Err(e @ PortError::Auth(_)) => {
            auth.invalidate().await;
            Err(e)
        }
        other => other,
    }
}

/// Read and check the server greeting of an implicit-TLS connection.
pub(super) async fn read_greeting<S: ImapStream>(client: &mut Client<S>) -> PortResult<()> {
    let resp = match client.read_response().await {
        Err(e) => return Err(map_io_error(&e)),
        Ok(None) => {
            return Err(PortError::Offline(
                "connection closed before greeting".into(),
            ));
        }
        Ok(Some(r)) => r,
    };
    match resp.parsed() {
        Response::Data {
            status: Status::Ok, ..
        } => Ok(()),
        Response::Data {
            status: Status::Bye,
            ..
        } => Err(PortError::Transient(
            "server refused the connection (BYE)".into(),
        )),
        other => Err(PortError::Permanent(format!(
            "unexpected IMAP greeting: {other:?}"
        ))),
    }
}

async fn read_line<S: AsyncRead + Unpin>(s: &mut S) -> PortResult<String> {
    let mut buf = Vec::new();
    loop {
        // One byte at a time on purpose: nothing after the tagged reply may be consumed
        // because the next bytes on the wire belong to the TLS handshake.
        let b = s.read_u8().await.map_err(|e| map_io_error(&e))?;
        buf.push(b);
        if b == b'\n' {
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        if buf.len() > MAX_LINE {
            return Err(PortError::Permanent("overlong line before STARTTLS".into()));
        }
    }
}

/// True when a `* CAPABILITY ...` line advertises `STARTTLS`.
pub(super) fn advertises_starttls(line: &str) -> bool {
    let up = line.to_ascii_uppercase();
    up.starts_with("* CAPABILITY") && up.split_whitespace().any(|a| a == "STARTTLS")
}

/// Send `tag command` and collect the untagged lines up to the tagged completion.
async fn plain_command<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    tag: &str,
    command: &str,
) -> PortResult<Vec<String>> {
    let io = async {
        s.write_all(format!("{tag} {command}\r\n").as_bytes())
            .await?;
        s.flush().await
    };
    io.await.map_err(|e| map_io_error(&e))?;
    let prefix = format!("{tag} ");
    let mut untagged = Vec::new();
    loop {
        let line = read_line(s).await?;
        if let Some(rest) = line.strip_prefix(&prefix) {
            return if rest.to_ascii_uppercase().starts_with("OK") {
                Ok(untagged)
            } else {
                Err(PortError::Permanent(format!(
                    "{command} rejected: {}",
                    rest.trim()
                )))
            };
        }
        untagged.push(line);
    }
}

/// Plaintext phase of `STARTTLS`: check the greeting, require the `STARTTLS` capability (a
/// plaintext session is never used, so its absence is [`PortError::Permanent`]) and issue the
/// command. The caller starts the TLS handshake on the same stream afterwards.
pub(super) async fn negotiate_starttls<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
) -> PortResult<()> {
    let greeting = read_line(s).await?;
    let up = greeting.to_ascii_uppercase();
    if up.starts_with("* BYE") {
        return Err(PortError::Transient(
            "server refused the connection (BYE)".into(),
        ));
    }
    if !up.starts_with("* OK") {
        return Err(PortError::Permanent(format!(
            "unexpected IMAP greeting: {}",
            greeting.trim()
        )));
    }
    let caps = plain_command(s, "tb0", "CAPABILITY").await?;
    if !caps.iter().any(|l| advertises_starttls(l)) {
        return Err(PortError::Permanent(
            "server does not offer STARTTLS; refusing to continue in plaintext".into(),
        ));
    }
    plain_command(s, "tb1", "STARTTLS").await?;
    Ok(())
}
