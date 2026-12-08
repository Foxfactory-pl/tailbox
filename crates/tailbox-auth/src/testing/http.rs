//! [`FakeHttp`]: scripted responses keyed by method and exact URL.

use crate::http::{HttpClient, HttpRequest, HttpResponse};
use async_trait::async_trait;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use tailbox_core::PortResult;
use tailbox_core::testing::Probe;

/// One request seen by [`FakeHttp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    /// `GET`, `POST` ...
    pub method: String,
    /// Full URL.
    pub url: String,
    /// Body decoded as UTF-8 (lossy).
    pub body: String,
}

impl RecordedRequest {
    /// Value of a form field in an `application/x-www-form-urlencoded` body.
    pub fn form_value(&self, name: &str) -> Option<String> {
        url::form_urlencoded::parse(self.body.as_bytes())
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    }
}

#[derive(Debug, Default)]
struct State {
    routes: HashMap<(String, String), VecDeque<(u16, String)>>,
    requests: Vec<RecordedRequest>,
}

/// [`HttpClient`] with scripted responses.
///
/// Responses are queued per `(method, url)`; the last queued response repeats. A request
/// with no route gets `404`. Every request that passes the probe is recorded. `execute`
/// yields to the scheduler once, so concurrent callers really interleave in tests.
///
/// ```
/// # tokio_test_block_on(async {
/// use tailbox_auth::http::{get_text, HttpClient};
/// use tailbox_auth::testing::FakeHttp;
/// let http = FakeHttp::new();
/// http.on_get("https://example.org/a", 200, "hello");
/// assert_eq!(get_text(&http, "https://example.org/a").await.unwrap().as_deref(), Some("hello"));
/// assert_eq!(get_text(&http, "https://example.org/b").await.unwrap(), None);
/// assert_eq!(http.requests().len(), 2);
/// # });
/// # fn tokio_test_block_on<F: std::future::Future>(f: F) -> F::Output {
/// #     tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(f)
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakeHttp {
    state: Arc<Mutex<State>>,
    probe: Probe,
}

impl FakeHttp {
    /// A client with no routes (every request gets 404).
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue a response for `method url`.
    pub fn on(&self, method: &str, url: &str, status: u16, body: impl Into<String>) {
        self.state()
            .routes
            .entry((method.to_ascii_uppercase(), url.to_string()))
            .or_default()
            .push_back((status, body.into()));
    }

    /// Queue a response for `GET url`.
    pub fn on_get(&self, url: &str, status: u16, body: impl Into<String>) {
        self.on("GET", url, status, body);
    }

    /// Queue a response for `POST url`.
    pub fn on_post(&self, url: &str, status: u16, body: impl Into<String>) {
        self.on("POST", url, status, body);
    }

    /// Requests seen so far, oldest first.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state().requests.clone()
    }

    /// Requests to `url` (any method).
    pub fn requests_to(&self, url: &str) -> Vec<RecordedRequest> {
        self.state()
            .requests
            .iter()
            .filter(|r| r.url == url)
            .cloned()
            .collect()
    }

    /// Failure injection (shared with clones): make the next request fail, go offline ...
    pub fn probe(&self) -> &Probe {
        &self.probe
    }
}

#[async_trait]
impl HttpClient for FakeHttp {
    async fn execute(&self, request: HttpRequest) -> PortResult<HttpResponse> {
        tokio::task::yield_now().await;
        let method = request.method().as_str().to_string();
        let url = request.uri().to_string();
        self.probe.enter(format!("{method} {url}"))?;
        let body = String::from_utf8_lossy(request.body()).into_owned();
        let (status, text) = {
            let mut st = self.state();
            st.requests.push(RecordedRequest {
                method: method.clone(),
                url: url.clone(),
                body,
            });
            match st.routes.get_mut(&(method, url)) {
                Some(q) if q.len() > 1 => q.pop_front().unwrap_or((404, String::new())),
                Some(q) => q.front().cloned().unwrap_or((404, String::new())),
                None => (404, String::new()),
            }
        };
        Ok(http::Response::builder()
            .status(status)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(text.into_bytes())
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tailbox_core::PortError;

    fn post(url: &str, body: &str) -> HttpRequest {
        http::Request::post(url)
            .body(body.as_bytes().to_vec())
            .unwrap()
    }

    #[tokio::test]
    async fn queued_responses_then_last_repeats() {
        let h = FakeHttp::new();
        h.on_post("http://t/token", 500, "a");
        h.on_post("http://t/token", 200, "b");
        let r1 = h.execute(post("http://t/token", "x=1&y=2")).await.unwrap();
        let r2 = h.execute(post("http://t/token", "")).await.unwrap();
        let r3 = h.execute(post("http://t/token", "")).await.unwrap();
        assert_eq!(r1.status(), 500);
        assert_eq!(r2.body(), b"b");
        assert_eq!(r3.body(), b"b");
        assert_eq!(h.requests_to("http://t/token").len(), 3);
        assert_eq!(h.requests()[0].form_value("y").as_deref(), Some("2"));
        assert_eq!(h.requests()[0].form_value("z"), None);
    }

    #[tokio::test]
    async fn failure_injection() {
        let h = FakeHttp::new();
        h.probe().set_offline(true);
        assert!(matches!(
            h.execute(post("http://t/", "")).await,
            Err(PortError::Offline(_))
        ));
        assert!(h.requests().is_empty());
        h.probe().clear_failures();
        assert_eq!(
            h.execute(post("http://t/", "")).await.unwrap().status(),
            404
        );
    }
}
