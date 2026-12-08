//! One-shot loopback redirect listener (RFC 8252 §7.3, DESIGN.md §6).
//!
//! Binds only to `127.0.0.1` on a random port and waits for the authorization server's
//! redirect. Exactly one callback request is processed: the first request to `/` that
//! carries `code`, `state` or `error`. Its `state` must match, and the listener is
//! closed right after. Speculative connections that never send a request, and requests
//! for other paths (`/favicon.ico`), are answered with 404 or ignored and do not count.

use crate::Redacted;
use std::net::Ipv4Addr;
use std::time::Duration;
use tailbox_core::{PortError, PortResult};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

/// Largest request head we read before giving up on a connection.
const MAX_HEAD: usize = 8 * 1024;

const PAGE_OK: &str = "<!doctype html><meta charset=utf-8><title>Tailbox</title>\
<body style=\"font-family:sans-serif;text-align:center;margin-top:20vh\">\
<h1>Signed in</h1><p>You can close this tab and return to Tailbox.</p></body>";

const PAGE_ERR: &str = "<!doctype html><meta charset=utf-8><title>Tailbox</title>\
<body style=\"font-family:sans-serif;text-align:center;margin-top:20vh\">\
<h1>Sign-in failed</h1><p>Return to Tailbox for details.</p></body>";

/// The listener, bound and waiting.
#[derive(Debug)]
pub(crate) struct Loopback {
    listener: TcpListener,
    port: u16,
}

/// What a request turned out to be.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// The authorization server's redirect, with its query parameters.
    Callback(Vec<(String, String)>),
    /// Anything else.
    Other,
}

impl Loopback {
    /// Bind `127.0.0.1:0`.
    pub(crate) async fn bind() -> PortResult<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|e| PortError::Permanent(format!("cannot open the sign-in listener: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| PortError::Permanent(format!("sign-in listener: {e}")))?
            .port();
        Ok(Self { listener, port })
    }

    /// The redirect URI to register with the authorization request.
    pub(crate) fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    /// Wait (at most `timeout`) for the callback and return the authorization code.
    pub(crate) async fn wait_for_code(
        self,
        expected_state: &str,
        timeout: Duration,
    ) -> PortResult<Redacted<String>> {
        tokio::time::timeout(timeout, self.serve(expected_state))
            .await
            .map_err(|_| {
                PortError::Auth(format!(
                    "sign-in timed out after {} s waiting for the browser",
                    timeout.as_secs()
                ))
            })?
    }

    async fn serve(self, expected_state: &str) -> PortResult<Redacted<String>> {
        let mut readers = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (stream, _) = accepted.map_err(|e| PortError::Transient(format!("sign-in listener: {e}")))?;
                    readers.spawn(read_head(stream));
                }
                Some(joined) = readers.join_next(), if !readers.is_empty() => {
                    let Ok(Some((mut stream, head))) = joined else { continue };
                    match classify(&head) {
                        Request::Other => respond(&mut stream, "404 Not Found", "").await,
                        Request::Callback(params) => {
                            let result = check_callback(&params, expected_state);
                            let page = if result.is_ok() { PAGE_OK } else { PAGE_ERR };
                            let status = if result.is_ok() { "200 OK" } else { "400 Bad Request" };
                            respond(&mut stream, status, page).await;
                            return result;
                        }
                    }
                }
            }
        }
    }
}

/// Read until the end of the request head; `None` if the peer closes first or sends too much.
async fn read_head(mut stream: TcpStream) -> Option<(TcpStream, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.windows(2).any(|w| w == b"\n\n") {
            return Some((stream, String::from_utf8_lossy(&buf).into_owned()));
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
    }
}

/// Decide whether a request head is the OAuth callback.
fn classify(head: &str) -> Request {
    let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
    let (Some("GET"), Some(target)) = (parts.next(), parts.next()) else {
        return Request::Other;
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/" {
        return Request::Other;
    }
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if params
        .iter()
        .any(|(k, _)| k == "code" || k == "state" || k == "error")
    {
        Request::Callback(params)
    } else {
        Request::Other
    }
}

/// Validate the callback parameters and extract the code.
fn check_callback(
    params: &[(String, String)],
    expected_state: &str,
) -> PortResult<Redacted<String>> {
    let get = |name: &str| {
        params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    if let Some(error) = get("error") {
        let detail = get("error_description")
            .map(|d| format!(": {d}"))
            .unwrap_or_default();
        return Err(PortError::Auth(format!(
            "the provider refused sign-in ({error}){detail}"
        )));
    }
    // Constant-time comparison is unnecessary: the state is single-use and local.
    if get("state") != Some(expected_state) {
        return Err(PortError::Auth(
            "sign-in response has a wrong or missing state".into(),
        ));
    }
    match get("code") {
        Some(code) if !code.is_empty() => Ok(Redacted::new(code.to_string())),
        _ => Err(PortError::Auth(
            "sign-in response has no authorization code".into(),
        )),
    }
}

async fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // The browser may already be gone; the result is what matters, not the page.
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;

    /// Send one raw request to `port`, return the response text.
    pub(crate) async fn send(port: u16, raw: &str) -> String {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out).await;
        out
    }

    fn get(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
    }

    #[test]
    fn classify_requests() {
        assert_eq!(classify("POST /?code=1 HTTP/1.1\r\n\r\n"), Request::Other);
        assert_eq!(
            classify("GET /favicon.ico HTTP/1.1\r\n\r\n"),
            Request::Other
        );
        assert_eq!(classify("GET / HTTP/1.1\r\n\r\n"), Request::Other);
        assert_eq!(classify(""), Request::Other);
        assert_eq!(
            classify("GET /?code=a%2Fb&state=s HTTP/1.1\r\n\r\n"),
            Request::Callback(vec![
                ("code".into(), "a/b".into()),
                ("state".into(), "s".into())
            ])
        );
    }

    #[test]
    fn check_callback_cases() {
        let p = |v: &[(&str, &str)]| {
            v.iter()
                .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            check_callback(&p(&[("code", "c"), ("state", "s")]), "s")
                .unwrap()
                .expose(),
            "c"
        );
        let e = check_callback(&p(&[("code", "c"), ("state", "x")]), "s").unwrap_err();
        assert!(matches!(e, PortError::Auth(m) if m.contains("state")));
        let e = check_callback(&p(&[("code", "c")]), "s").unwrap_err();
        assert!(matches!(e, PortError::Auth(m) if m.contains("state")));
        let e = check_callback(&p(&[("state", "s"), ("code", "")]), "s").unwrap_err();
        assert!(matches!(e, PortError::Auth(m) if m.contains("no authorization code")));
        let e = check_callback(
            &p(&[
                ("error", "access_denied"),
                ("error_description", "user said no"),
            ]),
            "s",
        )
        .unwrap_err();
        assert_eq!(
            e,
            PortError::Auth("the provider refused sign-in (access_denied): user said no".into())
        );
        let e = check_callback(&p(&[("error", "access_denied")]), "s").unwrap_err();
        assert_eq!(
            e,
            PortError::Auth("the provider refused sign-in (access_denied)".into())
        );
    }

    #[tokio::test]
    async fn binds_to_loopback_and_takes_one_callback() {
        let lb = Loopback::bind().await.unwrap();
        let port = lb.port;
        assert_eq!(lb.redirect_uri(), format!("http://127.0.0.1:{port}/"));
        assert!(lb.listener.local_addr().unwrap().ip().is_loopback());
        let server = tokio::spawn(lb.wait_for_code("st", Duration::from_secs(5)));
        // An idle pre-connect, a closed connection and a favicon request do not count.
        let idle = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        drop(
            TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap(),
        );
        assert!(
            send(port, &get("/favicon.ico"))
                .await
                .starts_with("HTTP/1.1 404")
        );
        let page = send(port, &get("/?state=st&code=the-code")).await;
        assert!(page.starts_with("HTTP/1.1 200 OK"));
        assert!(page.contains("Signed in"));
        assert_eq!(server.await.unwrap().unwrap().expose(), "the-code");
        drop(idle);
        // The listener is gone: nothing accepts on the port any more.
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn wrong_state_fails_and_shows_error_page() {
        let lb = Loopback::bind().await.unwrap();
        let port = lb.port;
        let server = tokio::spawn(lb.wait_for_code("expected", Duration::from_secs(5)));
        let page = send(port, &get("/?state=forged&code=c")).await;
        assert!(page.starts_with("HTTP/1.1 400"));
        assert!(page.contains("Sign-in failed"));
        assert!(matches!(server.await.unwrap(), Err(PortError::Auth(_))));
    }

    #[tokio::test]
    async fn oversized_or_truncated_heads_are_ignored() {
        let lb = Loopback::bind().await.unwrap();
        let port = lb.port;
        let server = tokio::spawn(lb.wait_for_code("s", Duration::from_secs(5)));
        let huge = format!("GET /?x={} HTTP/1.1\r\n", "a".repeat(MAX_HEAD + 10));
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let _ = s.write_all(huge.as_bytes()).await;
        drop(s);
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        s.write_all(b"GET /?state=s").await.unwrap();
        drop(s);
        let page = send(port, "GET /?state=s&code=k HTTP/1.0\n\n").await;
        assert!(page.starts_with("HTTP/1.1 200"));
        assert_eq!(server.await.unwrap().unwrap().expose(), "k");
    }

    #[tokio::test(start_paused = true)]
    async fn times_out() {
        let lb = Loopback::bind().await.unwrap();
        let err = lb
            .wait_for_code("s", Duration::from_secs(300))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            PortError::Auth("sign-in timed out after 300 s waiting for the browser".into())
        );
    }
}
