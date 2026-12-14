//! The HTTP port used for `OAuth2` token requests and autoconfig lookups.
//!
//! [`HttpClient`] keeps the network out of unit tests: tests use
//! `testing::FakeHttp` (feature `test-fakes`), production uses [`ReqwestHttp`]
//! (rustls with the system certificate store, redirects disabled).

use async_trait::async_trait;
use std::time::Duration;
use tailbox_core::{PortError, PortResult};

/// An HTTP request with a byte body (the same type the `oauth2` crate uses).
pub type HttpRequest = http::Request<Vec<u8>>;
/// An HTTP response with a byte body.
pub type HttpResponse = http::Response<Vec<u8>>;

/// Executes HTTP requests. Implementations must not follow redirects (the `oauth2`
/// crate requires this to rule out SSRF) and map transport failures to
/// [`PortError::Offline`] or [`PortError::Transient`]. Non-2xx statuses are *not*
/// errors at this level; they come back as a response.
#[async_trait]
pub trait HttpClient: Send + Sync {
    /// Send `request` and return the response.
    async fn execute(&self, request: HttpRequest) -> PortResult<HttpResponse>;
}

/// Largest response body accepted (autoconfig XML, ISPDB and token endpoint replies are a few
/// KiB). A hostile host cannot make setup buffer more than this.
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// `GET url` and return the body as text: `Ok(None)` for 404/410 (nothing published
/// there), an error for other non-2xx statuses or a non-UTF-8 body.
pub async fn get_text(http: &dyn HttpClient, url: &str) -> PortResult<Option<String>> {
    let request = http::Request::get(url)
        .header(http::header::ACCEPT, "application/xml, text/xml, */*")
        .body(Vec::new())
        .map_err(|e| PortError::Permanent(format!("invalid URL {url}: {e}")))?;
    let response = http.execute(request).await?;
    let status = response.status();
    if status == http::StatusCode::NOT_FOUND || status == http::StatusCode::GONE {
        return Ok(None);
    }
    if !status.is_success() {
        let msg = format!("GET {url}: HTTP {status}");
        return Err(if status.is_server_error() {
            PortError::Transient(msg)
        } else {
            PortError::Permanent(msg)
        });
    }
    let body = response.into_body();
    if body.len() > MAX_BODY_BYTES {
        return Err(PortError::Permanent(format!(
            "GET {url}: response too large"
        )));
    }
    String::from_utf8(body)
        .map(Some)
        .map_err(|_| PortError::Permanent(format!("GET {url}: body is not UTF-8")))
}

/// Production [`HttpClient`] on `reqwest` (rustls, system CA store via
/// `rustls-platform-verifier`, redirects off, 10 s connect / 30 s total timeout).
#[derive(Debug, Clone)]
pub struct ReqwestHttp {
    client: reqwest::Client,
}

impl ReqwestHttp {
    /// Build the client.
    pub fn new() -> PortResult<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("Tailbox/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| PortError::Permanent(format!("HTTP client: {e}")))?;
        Ok(Self { client })
    }
}

fn map_reqwest_error(e: &reqwest::Error) -> PortError {
    if e.is_connect() || e.is_timeout() {
        PortError::Offline(e.to_string())
    } else {
        PortError::Transient(e.to_string())
    }
}

#[async_trait]
impl HttpClient for ReqwestHttp {
    async fn execute(&self, request: HttpRequest) -> PortResult<HttpResponse> {
        let request = reqwest::Request::try_from(request)
            .map_err(|e| PortError::Permanent(format!("invalid request: {e}")))?;
        let mut response = self
            .client
            .execute(request)
            .await
            .map_err(|e| map_reqwest_error(&e))?;
        let mut builder = http::Response::builder()
            .status(response.status())
            .version(response.version());
        for (name, value) in response.headers() {
            builder = builder.header(name, value);
        }
        let too_large = || PortError::Permanent("HTTP response too large".into());
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BODY_BYTES as u64)
        {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| map_reqwest_error(&e))? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        builder
            .body(body)
            .map_err(|e| PortError::Transient(format!("invalid response: {e}")))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;

    #[tokio::test]
    async fn get_text_status_mapping() {
        let h = FakeHttp::new();
        h.on_get("https://a.test/ok", 200, "body");
        h.on_get("https://a.test/gone", 410, "");
        h.on_get("https://a.test/err", 503, "");
        h.on_get("https://a.test/forbidden", 403, "");
        assert_eq!(
            get_text(&h, "https://a.test/ok").await.unwrap().as_deref(),
            Some("body")
        );
        assert_eq!(get_text(&h, "https://a.test/gone").await.unwrap(), None);
        assert!(matches!(
            get_text(&h, "https://a.test/err").await,
            Err(PortError::Transient(_))
        ));
        assert!(matches!(
            get_text(&h, "https://a.test/forbidden").await,
            Err(PortError::Permanent(_))
        ));
        assert!(matches!(
            get_text(&h, "not a uri\n").await,
            Err(PortError::Permanent(_))
        ));
        h.on_get("https://a.test/big", 200, "x".repeat(MAX_BODY_BYTES + 1));
        assert!(matches!(
            get_text(&h, "https://a.test/big").await,
            Err(PortError::Permanent(_))
        ));
        assert!(ReqwestHttp::new().is_ok());
    }
}
