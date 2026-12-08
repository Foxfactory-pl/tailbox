//! Tests of the sign-in and refresh flow: PKCE, `state`, loopback, token exchange and
//! error mapping, with [`FakeHttp`] and, in two tests, a real token endpoint on
//! 127.0.0.1 driven through [`ReqwestHttp`](crate::ReqwestHttp).

use super::*;
use crate::testing::FakeHttp;
use base64::Engine as _;
use sha2::Digest as _;
use std::sync::{Arc, Mutex};
use tailbox_core::testing::{FakeBrowserLauncher, FakeClock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) const TOKEN_URL: &str = "https://auth.test/token";

pub(crate) fn test_client() -> OAuthClient {
    OAuthClient::google()
        .with_client_id("cid")
        .with_client_secret(Some(Secret::new("csec")))
        .with_endpoints("https://auth.test/auth", TOKEN_URL)
}

pub(crate) fn token_json(access: &str, refresh: Option<&str>, expires_in: Option<u64>) -> String {
    let mut v = serde_json::json!({ "access_token": access, "token_type": "Bearer" });
    if let Some(r) = refresh {
        v["refresh_token"] = r.into();
    }
    if let Some(e) = expires_in {
        v["expires_in"] = e.into();
    }
    v.to_string()
}

/// What the simulated user + provider do when the browser opens.
#[derive(Clone, Copy)]
pub(crate) enum Answer {
    Code,
    WrongState,
    Deny,
    Nothing,
}

/// A browser that plays the user and the authorization server: it reads the URL and
/// sends the redirect to the loopback listener.
pub(crate) struct ScriptedBrowser {
    answer: Answer,
    opened: Arc<Mutex<Vec<String>>>,
}

impl ScriptedBrowser {
    pub(crate) fn new(answer: Answer) -> Self {
        Self {
            answer,
            opened: Arc::default(),
        }
    }
    fn url(&self) -> url::Url {
        url::Url::parse(&self.opened.lock().unwrap()[0]).unwrap()
    }
    pub(crate) fn param(&self, name: &str) -> Option<String> {
        self.url()
            .query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    }
}

impl BrowserLauncher for ScriptedBrowser {
    fn open(&self, url: &str) -> PortResult<()> {
        self.opened.lock().unwrap().push(url.to_string());
        let parsed = url::Url::parse(url).unwrap();
        let get = |n: &str| {
            parsed
                .query_pairs()
                .find(|(k, _)| k == n)
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default()
        };
        let redirect = url::Url::parse(&get("redirect_uri")).unwrap();
        let query = match self.answer {
            Answer::Code => format!("code=auth-code-123&state={}&scope=x", get("state")),
            Answer::WrongState => "code=auth-code-123&state=forged".to_string(),
            Answer::Deny => format!("error=access_denied&state={}", get("state")),
            Answer::Nothing => return Ok(()),
        };
        let port = redirect.port().unwrap();
        tokio::spawn(async move {
            super::super::loopback::tests::send(
                port,
                &format!("GET /?{query} HTTP/1.1\r\nHost: x\r\n\r\n"),
            )
            .await
        });
        Ok(())
    }
}

async fn run(http: &FakeHttp, browser: &ScriptedBrowser) -> PortResult<TokenSet> {
    let clock = FakeClock::at(Timestamp::from_secs(1_000));
    sign_in(&test_client(), Some("me@gmail.com"), http, browser, &clock).await
}

#[tokio::test]
async fn full_pkce_loopback_flow() {
    let http = FakeHttp::new();
    http.on_post(TOKEN_URL, 200, token_json("at-1", Some("rt-1"), Some(3599)));
    let browser = ScriptedBrowser::new(Answer::Code);
    let tokens = run(&http, &browser).await.unwrap();
    assert_eq!(tokens.access_token.expose(), "at-1");
    assert_eq!(tokens.refresh_token.as_ref().unwrap().expose(), "rt-1");
    assert_eq!(tokens.expires_at, Timestamp::from_secs(1_000 + 3599));

    // Authorization request.
    let url = browser.url();
    assert_eq!(
        url.as_str().split('?').next(),
        Some("https://auth.test/auth")
    );
    assert_eq!(browser.param("response_type").as_deref(), Some("code"));
    assert_eq!(browser.param("client_id").as_deref(), Some("cid"));
    assert_eq!(
        browser.param("scope").as_deref(),
        Some("https://mail.google.com/")
    );
    assert_eq!(browser.param("access_type").as_deref(), Some("offline"));
    assert_eq!(browser.param("prompt").as_deref(), Some("consent"));
    assert_eq!(browser.param("login_hint").as_deref(), Some("me@gmail.com"));
    assert_eq!(
        browser.param("code_challenge_method").as_deref(),
        Some("S256")
    );
    let redirect = browser.param("redirect_uri").unwrap();
    assert!(redirect.starts_with("http://127.0.0.1:"), "{redirect}");
    let state = browser.param("state").unwrap();
    assert!(state.len() >= 16);

    // Token request: the verifier matches the S256 challenge.
    let reqs = http.requests_to(TOKEN_URL);
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    assert_eq!(r.method, "POST");
    assert_eq!(
        r.form_value("grant_type").as_deref(),
        Some("authorization_code")
    );
    assert_eq!(r.form_value("code").as_deref(), Some("auth-code-123"));
    assert_eq!(r.form_value("redirect_uri"), Some(redirect));
    assert_eq!(r.form_value("client_id").as_deref(), Some("cid"));
    assert_eq!(r.form_value("client_secret").as_deref(), Some("csec"));
    let verifier = r.form_value("code_verifier").unwrap();
    assert!((43..=128).contains(&verifier.len()));
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    assert_eq!(browser.param("code_challenge"), Some(challenge));
}

#[tokio::test]
async fn each_sign_in_uses_fresh_state_and_verifier() {
    let http = FakeHttp::new();
    http.on_post(TOKEN_URL, 200, token_json("at", Some("rt"), None));
    let (b1, b2) = (
        ScriptedBrowser::new(Answer::Code),
        ScriptedBrowser::new(Answer::Code),
    );
    let t = run(&http, &b1).await.unwrap();
    assert_eq!(t.expires_at, Timestamp::from_secs(1_000 + 3600)); // default lifetime
    run(&http, &b2).await.unwrap();
    assert_ne!(b1.param("state"), b2.param("state"));
    assert_ne!(b1.param("code_challenge"), b2.param("code_challenge"));
    let reqs = http.requests_to(TOKEN_URL);
    assert_ne!(
        reqs[0].form_value("code_verifier"),
        reqs[1].form_value("code_verifier")
    );
}

#[tokio::test]
async fn placeholder_client_fails_before_opening_the_browser() {
    let browser = FakeBrowserLauncher::new();
    let client = OAuthClient::microsoft().with_client_id("tailbox-placeholder-x");
    let err = sign_in(&client, None, &FakeHttp::new(), &browser, &FakeClock::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, PortError::Permanent(ref m) if m.contains("PROVIDERS.md")),
        "{err}"
    );
    assert!(browser.opened().is_empty());
}

#[tokio::test]
async fn browser_failure_is_reported() {
    let browser = FakeBrowserLauncher::new();
    browser.fail_next(PortError::Permanent("no browser".into()));
    let err = sign_in(
        &test_client(),
        None,
        &FakeHttp::new(),
        &browser,
        &FakeClock::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(err, PortError::Permanent("no browser".into()));
}

#[tokio::test]
async fn denied_or_forged_callbacks_never_reach_the_token_endpoint() {
    for answer in [Answer::Deny, Answer::WrongState] {
        let http = FakeHttp::new();
        http.on_post(TOKEN_URL, 200, token_json("at", Some("rt"), None));
        let err = run(&http, &ScriptedBrowser::new(answer)).await.unwrap_err();
        assert!(matches!(err, PortError::Auth(_)), "{err}");
        assert!(http.requests().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn sign_in_times_out() {
    let err = sign_in_with_timeout(
        &test_client(),
        None,
        &FakeHttp::new(),
        &ScriptedBrowser::new(Answer::Nothing),
        &FakeClock::new(),
        SIGN_IN_TIMEOUT,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, PortError::Auth(ref m) if m.contains("timed out after 300 s")),
        "{err}"
    );
}

#[tokio::test]
async fn missing_refresh_token_is_an_auth_error() {
    let http = FakeHttp::new();
    http.on_post(TOKEN_URL, 200, token_json("at", None, Some(60)));
    let err = run(&http, &ScriptedBrowser::new(Answer::Code))
        .await
        .unwrap_err();
    assert!(
        matches!(err, PortError::Auth(ref m) if m.contains("no refresh token")),
        "{err}"
    );
}

#[tokio::test]
async fn token_endpoint_errors_are_mapped_without_leaking_bodies() {
    type Check = fn(&PortError) -> bool;
    let cases: [(u16, &str, Check); 6] = [
        (
            400,
            r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#,
            |e| matches!(e, PortError::Auth(m) if m.contains("invalid_grant: Token has been expired")),
        ),
        (
            401,
            r#"{"error":"invalid_client"}"#,
            |e| matches!(e, PortError::Permanent(m) if m.contains("PROVIDERS.md")),
        ),
        (
            400,
            r#"{"error":"unauthorized_client"}"#,
            |e| matches!(e, PortError::Permanent(m) if m.contains("client id")),
        ),
        (
            400,
            r#"{"error":"invalid_scope"}"#,
            |e| matches!(e, PortError::Permanent(m) if m.contains("invalid_scope")),
        ),
        (
            503,
            "<html>down</html>",
            |e| matches!(e, PortError::Transient(m) if m.contains("503")),
        ),
        (
            200,
            r#"{"access_token": "leaky-secret""#,
            |e| matches!(e, PortError::Permanent(m) if !m.contains("leaky")),
        ),
    ];
    for (status, body, check) in cases {
        let http = FakeHttp::new();
        http.on_post(TOKEN_URL, status, body);
        let err = refresh(&test_client(), &Secret::new("rt"), &http, &FakeClock::new())
            .await
            .unwrap_err();
        assert!(check(&err), "HTTP {status} {body} -> {err:?}");
    }
    let http = FakeHttp::new();
    http.probe().set_offline(true);
    let err = refresh(&test_client(), &Secret::new("rt"), &http, &FakeClock::new())
        .await
        .unwrap_err();
    assert!(matches!(err, PortError::Offline(_)));
}

#[test]
fn other_token_errors_are_transient() {
    let e = map_token_error(RequestTokenError::Other("odd content type".into()));
    assert!(matches!(e, PortError::Transient(m) if m.contains("odd content type")));
}

#[tokio::test]
async fn refresh_request_and_rotation() {
    let http = FakeHttp::new();
    http.on_post(TOKEN_URL, 200, token_json("at-2", Some("rt-2"), Some(120)));
    let clock = FakeClock::at(Timestamp::from_secs(50));
    let t = refresh(&test_client(), &Secret::new("rt-1"), &http, &clock)
        .await
        .unwrap();
    assert_eq!(t.access_token.expose(), "at-2");
    assert_eq!(t.refresh_token.unwrap().expose(), "rt-2");
    assert_eq!(t.expires_at, Timestamp::from_secs(170));
    let r = &http.requests_to(TOKEN_URL)[0];
    assert_eq!(r.form_value("grant_type").as_deref(), Some("refresh_token"));
    assert_eq!(r.form_value("refresh_token").as_deref(), Some("rt-1"));
    assert_eq!(
        r.form_value("scope").as_deref(),
        Some("https://mail.google.com/")
    );
}

#[tokio::test]
async fn invalid_endpoints_are_permanent_errors() {
    let bad = test_client().with_endpoints("not a url", TOKEN_URL);
    let err = sign_in(
        &bad,
        None,
        &FakeHttp::new(),
        &FakeBrowserLauncher::new(),
        &FakeClock::new(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, PortError::Permanent(ref m) if m.contains("authorization URL")),
        "{err}"
    );
    let bad = test_client().with_endpoints("https://a/auth", "::");
    let err = refresh(&bad, &Secret::new("r"), &FakeHttp::new(), &FakeClock::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, PortError::Permanent(ref m) if m.contains("token URL")),
        "{err}"
    );
}

// ------------------------------------------------ real token endpoint ----

/// A minimal token endpoint on 127.0.0.1: answers each POST with the next queued JSON
/// and records the request bodies. Shared with the provider tests.
pub(crate) struct TokenServer {
    pub(crate) url: String,
    pub(crate) bodies: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TokenServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TokenServer {
    pub(crate) async fn start(responses: Vec<(u16, String)>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = bodies.clone();
        let task = tokio::spawn(async move {
            let mut responses = responses.into_iter();
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let body = loop {
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if body.len() >= len {
                            break Some(body.to_string());
                        }
                    }
                };
                let Some(body) = body else { continue };
                seen.lock().unwrap().push(body);
                let (status, json) = responses.next().unwrap_or((500, String::new()));
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
                let _ = s.write_all(reply.as_bytes()).await;
                let _ = s.shutdown().await;
            }
        });
        Self { url, bodies, task }
    }
}

#[tokio::test]
async fn full_flow_against_a_real_token_endpoint() {
    let server = TokenServer::start(vec![(
        200,
        token_json("real-at", Some("real-rt"), Some(3600)),
    )])
    .await;
    let http = crate::ReqwestHttp::new().unwrap();
    let client = test_client().with_endpoints("https://auth.test/auth", server.url.clone());
    let browser = ScriptedBrowser::new(Answer::Code);
    let tokens = sign_in(&client, None, &http, &browser, &FakeClock::new())
        .await
        .unwrap();
    assert_eq!(tokens.access_token.expose(), "real-at");
    let body = server.bodies.lock().unwrap()[0].clone();
    assert!(body.contains("grant_type=authorization_code"));
    assert!(body.contains("code_verifier="));
}

#[tokio::test]
async fn reqwest_maps_connection_refused_to_offline() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    drop(listener);
    let http = crate::ReqwestHttp::new().unwrap();
    let client = test_client().with_endpoints("https://auth.test/auth", url);
    let err = refresh(&client, &Secret::new("rt"), &http, &FakeClock::new())
        .await
        .unwrap_err();
    assert!(matches!(err, PortError::Offline(_)), "{err:?}");
}
