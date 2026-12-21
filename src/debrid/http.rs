//! The shared HTTP layer for the debrid clients.
//!
//! A client builds a [`RequestSpec`] (pure, testable), [`send`] runs it with reqwest, and the client parses the
//! [`HttpReply`] (pure, tested on recorded JSON). Rate limits ([`Limiter`]) and retry waits ([`retry_delay`]) are pure
//! and take the clock as an argument.
//!
//! API checked against reqwest 0.13 (docs.rs/reqwest/0.13): `Client::builder`, `ClientBuilder::{redirect,
//! connect_timeout, user_agent}`, `redirect::Policy::none`, `Client::request`, `RequestBuilder::{header, body,
//! timeout, bearer_auth, send}`, `Response::{status, headers, bytes}`. Query strings and form bodies are built here
//! so the optional `query`, `form`, `json` and `multipart` features stay off.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use super::errors::DebridError;
use super::Service;
use crate::http_dl::rules::parse_retry_after;

/// An answer body larger than this is refused. Service answers are small JSON.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
pub const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    /// Real-Debrid's `torrents/addTorrent`.
    Put,
    /// Real-Debrid's `torrents/delete`.
    Delete,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Body {
    None,
    /// `application/x-www-form-urlencoded`, in order. Repeated keys are allowed (`magnets[]`).
    Form(Vec<(String, String)>),
    Json(String),
    /// A finished multipart body. See [`MultipartBuilder`].
    Multipart { boundary: String, bytes: Vec<u8> },
    /// A raw body with its own type: Real-Debrid takes a .torrent file as the whole PUT body.
    Raw { content_type: String, bytes: Vec<u8> },
}

/// One service call, not yet sent. `Debug` prints only the method and the endpoint label, because `bearer` and a
/// secret query value (TorBox `requestdl` puts the key in the URL) must never reach a log.
#[derive(Clone)]
pub struct RequestSpec {
    pub service: Service,
    /// A short fixed label for logs, like `torbox.checkcached`. Never a URL.
    pub endpoint: &'static str,
    pub method: Method,
    /// Scheme, host and path, with no query.
    pub base_url: String,
    pub query: Vec<(String, String)>,
    /// Sent as `Authorization: Bearer`. Never logged.
    pub bearer: Option<String>,
    pub body: Body,
    pub timeout: Duration,
}

impl fmt::Debug for RequestSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RequestSpec({:?} {})", self.method, self.endpoint)
    }
}

impl RequestSpec {
    pub fn new(service: Service, endpoint: &'static str, method: Method, base_url: String) -> Self {
        RequestSpec {
            service,
            endpoint,
            method,
            base_url,
            query: Vec::new(),
            bearer: None,
            body: Body::None,
            timeout: CALL_TIMEOUT,
        }
    }

    pub fn query(mut self, k: &str, v: impl Into<String>) -> Self {
        self.query.push((k.to_string(), v.into()));
        self
    }

    pub fn bearer(mut self, token: &str) -> Self {
        self.bearer = Some(token.to_string());
        self
    }

    pub fn body(mut self, b: Body) -> Self {
        self.body = b;
        self
    }

    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    /// The full URL. Holds secret query values: hand it to reqwest, never to a log.
    pub fn url(&self) -> String {
        if self.query.is_empty() {
            return self.base_url.clone();
        }
        format!("{}?{}", self.base_url, encode_pairs(&self.query))
    }

    pub fn content_type(&self) -> Option<String> {
        match &self.body {
            Body::None => None,
            Body::Form(_) => Some("application/x-www-form-urlencoded".to_string()),
            Body::Json(_) => Some("application/json".to_string()),
            Body::Multipart { boundary, .. } => Some(format!("multipart/form-data; boundary={boundary}")),
            Body::Raw { content_type, .. } => Some(content_type.clone()),
        }
    }

    pub fn body_bytes(&self) -> Option<Vec<u8>> {
        match &self.body {
            Body::None => None,
            Body::Form(p) => Some(encode_pairs(p).into_bytes()),
            Body::Json(s) => Some(s.clone().into_bytes()),
            Body::Multipart { bytes, .. } => Some(bytes.clone()),
            Body::Raw { bytes, .. } => Some(bytes.clone()),
        }
    }
}

/// Percent-encode everything except RFC 3986 unreserved characters.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn encode_pairs(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Builds a `multipart/form-data` body by hand (a text field or a file part per call).
pub struct MultipartBuilder {
    boundary: String,
    bytes: Vec<u8>,
}

impl MultipartBuilder {
    /// `boundary` must not occur in any part. Callers pass a fixed random-looking string.
    pub fn new(boundary: &str) -> Self {
        MultipartBuilder { boundary: boundary.to_string(), bytes: Vec::new() }
    }

    pub fn text(mut self, name: &str, value: &str) -> Self {
        self.bytes.extend_from_slice(
            format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", self.boundary, name, value)
                .as_bytes(),
        );
        self
    }

    pub fn file(mut self, name: &str, filename: &str, content_type: &str, data: &[u8]) -> Self {
        self.bytes.extend_from_slice(
            format!(
                "--{}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                self.boundary, name, filename, content_type
            )
            .as_bytes(),
        );
        self.bytes.extend_from_slice(data);
        self.bytes.extend_from_slice(b"\r\n");
        self
    }

    pub fn finish(mut self) -> Body {
        self.bytes.extend_from_slice(format!("--{}--\r\n", self.boundary).as_bytes());
        Body::Multipart { boundary: self.boundary, bytes: self.bytes }
    }
}

/// A service's answer, before parsing.
#[derive(Debug, Clone)]
pub struct HttpReply {
    pub status: u16,
    pub retry_after: Option<Duration>,
    pub body: String,
}

/// The client every debrid call uses: no redirects (the APIs never redirect), short connect timeout, a plain
/// `Maglev` user agent. HTTP/1.1 only, as before reqwest's `http2` feature was on for link downloads: this client has
/// no way back when a host refuses HTTP/2 (see `http_dl::client`).
pub fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent("Maglev")
        .build()
        .map_err(|e| e.to_string())
}

/// Run one request. A transport failure becomes `DEBRID_UNAVAILABLE` (retried by itself); the failure text is dropped
/// because reqwest errors can carry the URL, and a URL can carry a key.
pub async fn send(client: &reqwest::Client, spec: &RequestSpec) -> Result<HttpReply, DebridError> {
    let url = spec.url();
    let mut rb = match spec.method {
        Method::Get => client.get(url),
        Method::Post => client.post(url),
        Method::Put => client.put(url),
        Method::Delete => client.delete(url),
    };
    rb = rb.timeout(spec.timeout);
    if let Some(b) = &spec.bearer {
        rb = rb.bearer_auth(b);
    }
    if let Some(ct) = spec.content_type() {
        rb = rb.header("Content-Type", ct);
    }
    if let Some(bytes) = spec.body_bytes() {
        rb = rb.body(bytes);
    }
    let resp = rb.send().await.map_err(|_| DebridError::unreachable(spec.service))?;
    let status = resp.status().as_u16();
    let retry_after =
        parse_retry_after(resp.headers().get("retry-after").and_then(|v| v.to_str().ok()));
    let bytes = resp.bytes().await.map_err(|_| DebridError::unreachable(spec.service))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(DebridError::unreadable(spec.service, Some(status)));
    }
    Ok(HttpReply { status, retry_after, body: String::from_utf8_lossy(&bytes).into_owned() })
}

// ---- rate limits -----------------------------------------------------------------------------------------------

/// A sliding-window limiter with one or more windows, each `(max calls, window length in ms)`. Pure: the caller
/// passes the clock. A refused call is not recorded.
#[derive(Debug, Clone)]
pub struct Limiter {
    windows: Vec<(usize, u64)>,
    stamps: VecDeque<u64>,
}

impl Limiter {
    pub fn new(windows: &[(usize, u64)]) -> Self {
        Limiter { windows: windows.to_vec(), stamps: VecDeque::new() }
    }

    /// Maglev's own cap for ordinary TorBox calls: 120 a minute (the service allows 300).
    pub fn torbox_calls() -> Self {
        Limiter::new(&[(120, 60_000)])
    }

    /// `createtorrent`: 20 a minute. Maglev's cap for uncached adds (40 an hour) is a separate limiter, because a
    /// cached add does not count against the service's hourly limit.
    pub fn torbox_adds() -> Self {
        Limiter::new(&[(20, 60_000)])
    }

    pub fn torbox_uncached_adds() -> Self {
        Limiter::new(&[(40, 3_600_000)])
    }

    /// AllDebrid: 5 a second and 300 a minute (the service allows 12 and 600).
    pub fn alldebrid_calls() -> Self {
        Limiter::new(&[(5, 1_000), (300, 60_000)])
    }

    /// Real-Debrid: 200 a minute (the service allows 250, and a refused call still counts). No per-second cap: one add
    /// is five quick calls (look up, add, status, pick files, status) and must not be split by a wait.
    pub fn realdebrid_calls() -> Self {
        Limiter::new(&[(200, 60_000)])
    }

    /// Offcloud publishes no limit, so Maglev keeps to 10 a second and 60 a minute.
    pub fn offcloud_calls() -> Self {
        Limiter::new(&[(10, 1_000), (60, 60_000)])
    }

    /// Take a slot now (`Ok`) or say how many ms to wait (`Err`).
    pub fn acquire(&mut self, now_ms: u64) -> Result<(), u64> {
        let longest = self.windows.iter().map(|w| w.1).max().unwrap_or(0);
        while let Some(&front) = self.stamps.front() {
            if now_ms.saturating_sub(front) >= longest {
                self.stamps.pop_front();
            } else {
                break;
            }
        }
        let mut wait = 0u64;
        for &(max, len) in &self.windows {
            let in_window: Vec<u64> =
                self.stamps.iter().copied().filter(|t| now_ms.saturating_sub(*t) < len).collect();
            if in_window.len() >= max {
                // The oldest stamp that must age out for one slot to free up.
                let idx = in_window.len() - max;
                let frees_at = in_window[idx] + len;
                wait = wait.max(frees_at.saturating_sub(now_ms).max(1));
            }
        }
        if wait > 0 {
            return Err(wait);
        }
        self.stamps.push_back(now_ms);
        Ok(())
    }
}

/// How long to wait before attempt number `attempt` (0 is the first retry): 5 s, 15 s, 60 s, 5 min, then 5 min.
/// `jitter` is 0.0 to 1.0 and adds up to 20 %. A `Retry-After` longer than the computed wait replaces it.
pub fn retry_delay(attempt: u32, retry_after: Option<Duration>, jitter: f64) -> Duration {
    const STEPS: [u64; 5] = [5, 15, 60, 300, 300];
    let base = STEPS[(attempt as usize).min(STEPS.len() - 1)];
    let j = jitter.clamp(0.0, 1.0);
    let computed = Duration::from_millis(base * 1000 + (base as f64 * 1000.0 * 0.2 * j) as u64);
    match retry_after {
        Some(r) if r > computed => r,
        _ => computed,
    }
}

// ---- redaction -------------------------------------------------------------------------------------------------

/// Replace the value of `token=`, `apikey=`, `key=`, `check=`, `client_secret=`, `Bearer ` and the OAuth device code
/// in free text with `[key]`. A last line of defence for any text that might reach a log; the clients never put such
/// text there in the first place. The device code is matched only as a query or form field (`?code=`, `&code=`, a
/// leading `code=`, or `device_code=`), so an ordinary "error code=29" stays readable.
pub fn redact_secrets(s: &str) -> String {
    let mut out = s.to_string();
    for marker in ["token=", "apikey=", "key=", "check=", "device_code=", "?code=", "&code=", "client_secret=", "Bearer ", "bearer "] {
        let mut from = 0;
        while let Some(pos) = out[from..].find(marker) {
            let start = from + pos + marker.len();
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || c == '&' || c == '"' || c == '\'')
                .map(|i| start + i)
                .unwrap_or(out.len());
            out.replace_range(start..end, "[key]");
            from = start + "[key]".len();
        }
    }
    if let Some(rest) = out.strip_prefix("code=") {
        let end = rest.find(|c: char| c.is_whitespace() || c == '&' || c == '"' || c == '\'').unwrap_or(rest.len());
        out = format!("code=[key]{}", &rest[end..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_reserved_characters() {
        assert_eq!(percent_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(percent_encode("AZaz09-._~"), "AZaz09-._~");
    }

    #[test]
    fn debug_hides_token_and_url() {
        let spec = RequestSpec::new(Service::TorBox, "torbox.requestdl", Method::Get, "https://x/y".into())
            .query("token", "SECRETKEY")
            .bearer("SECRETKEY");
        let d = format!("{spec:?}");
        assert!(!d.contains("SECRETKEY"));
        assert!(d.contains("torbox.requestdl"));
        assert!(spec.url().contains("token=SECRETKEY"));
    }

    #[test]
    fn form_body_repeats_array_keys() {
        let spec = RequestSpec::new(Service::AllDebrid, "alldebrid.upload", Method::Post, "https://x".into())
            .body(Body::Form(vec![("magnets[]".into(), "magnet:?xt=urn:btih:abc".into())]));
        let b = String::from_utf8(spec.body_bytes().unwrap()).unwrap();
        assert_eq!(b, "magnets%5B%5D=magnet%3A%3Fxt%3Durn%3Abtih%3Aabc");
    }

    #[test]
    fn multipart_has_boundaries() {
        let body = MultipartBuilder::new("BB").text("seed", "1").file("file", "a.torrent", "application/x-bittorrent", b"d1:a").finish();
        match body {
            Body::Multipart { bytes, boundary } => {
                let s = String::from_utf8_lossy(&bytes).into_owned();
                assert_eq!(boundary, "BB");
                assert!(s.starts_with("--BB\r\nContent-Disposition: form-data; name=\"seed\"\r\n\r\n1\r\n"));
                assert!(s.ends_with("--BB--\r\n"));
                assert!(s.contains("filename=\"a.torrent\""));
            }
            _ => panic!("not multipart"),
        }
    }

    #[test]
    fn limiter_blocks_then_frees() {
        let mut l = Limiter::new(&[(2, 1000)]);
        assert_eq!(l.acquire(0), Ok(()));
        assert_eq!(l.acquire(100), Ok(()));
        assert_eq!(l.acquire(200), Err(800));
        assert_eq!(l.acquire(1000), Ok(()));
    }

    #[test]
    fn limiter_checks_every_window() {
        let mut l = Limiter::new(&[(5, 1000), (6, 60_000)]);
        for i in 0..5 {
            assert_eq!(l.acquire(i), Ok(()));
        }
        assert!(l.acquire(10).is_err());
        assert_eq!(l.acquire(1100), Ok(()));
        // The sixth call is in; the seventh hits the per-minute window, not the per-second one.
        assert_eq!(l.acquire(2200), Err(60_000 - 2200));
    }

    #[test]
    fn retry_delay_steps_and_retry_after() {
        assert_eq!(retry_delay(0, None, 0.0), Duration::from_secs(5));
        assert_eq!(retry_delay(2, None, 0.0), Duration::from_secs(60));
        assert_eq!(retry_delay(9, None, 0.0), Duration::from_secs(300));
        assert_eq!(retry_delay(0, Some(Duration::from_secs(120)), 0.0), Duration::from_secs(120));
        assert_eq!(retry_delay(0, Some(Duration::from_secs(1)), 0.0), Duration::from_secs(5));
    }

    #[test]
    fn redacts_keys_in_text() {
        let r = redact_secrets("GET /requestdl?token=abc123&id=4 Authorization: Bearer xyz789 apikey=q");
        assert!(!r.contains("abc123") && !r.contains("xyz789"));
        assert!(r.contains("token=[key]&id=4"));
        assert!(r.contains("apikey=[key]"));
    }

    #[test]
    fn redacts_the_device_code_but_not_an_error_code() {
        let r = redact_secrets("GET /device/credentials?client_id=X&code=DEVSECRET1 then error code=29 and error_code=8");
        assert!(!r.contains("DEVSECRET1"));
        assert!(r.contains("error code=29") && r.contains("error_code=8"), "{r}");
        assert!(!redact_secrets("client_id=a&client_secret=S2&code=DEVSECRET2&grant_type=x").contains("DEVSECRET2"));
        assert!(!redact_secrets("code=DEVSECRET3&grant_type=x").contains("DEVSECRET3"));
        assert!(!redact_secrets(r#"{"device_code":"x"} device_code=DEVSECRET4"#).contains("DEVSECRET4"));
    }
}
