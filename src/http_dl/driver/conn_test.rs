//! The connection test of pull request builds ("Test this download's connection" on a file the browser found): one
//! request for that file or stream, sent once over each protocol of Maglev's own downloader, with the headers and the
//! cookie a download of it sends. Nothing is stored and nothing follows from the answers. Kotlin then sends the same
//! request through OkHttp and Android's HttpEngine (`debug/ConnectionTest.kt`), so the four answers can be compared on
//! the phone that sees a site refuse Maglev. Only the redirect's host, never a header value, goes back to the app.

use std::time::{Duration, Instant};

use reqwest::header::{HeaderValue, CONTENT_TYPE, LOCATION, SERVER};
use serde::Serialize;

use super::*;
use crate::http_dl::client::{refused_by, Proto};

/// The bytes asked for: enough to tell a block page from the file, small enough to cost nothing.
pub(crate) const FIRST_BYTES: u64 = 64 * 1024;
/// How long one client gets to answer, and then again to send the first bytes.
const ONE_TRY: Duration = Duration::from_secs(20);

/// What Rust sent and what each of its two clients got back.
#[derive(Debug, Serialize)]
pub struct ConnTest {
    /// The link without a user name or password.
    pub url: String,
    /// The request's headers in order, as Rust sent them, for Kotlin to send the same. Kotlin passes on only which
    /// ones were there.
    pub headers: Vec<(String, String)>,
    /// The download proxy, so Kotlin's clients go through it too. `None` when no proxy is set.
    pub proxy: Option<String>,
    /// Names of headers reqwest refused to send (a value with a character it won't put in a header). They are left
    /// out of `headers`, so Kotlin's clients don't send them either.
    pub unsent: Vec<String>,
    pub results: Vec<ConnAnswer>,
}

/// One client's answer.
#[derive(Debug, Serialize)]
pub struct ConnAnswer {
    pub client: &'static str,
    pub status: Option<u16>,
    /// `http/1.1`, `h2` or `h3`: what the connection used.
    pub protocol: Option<String>,
    pub server: Option<String>,
    pub cf_ray: bool,
    pub content_type: Option<String>,
    /// The host a 3xx answer points to. No client follows it: each test is exactly one request.
    pub location_host: Option<String>,
    /// A Cloudflare block or challenge page came back (`block_page`).
    pub block_page: bool,
    /// The downloader's own refusal test (`client::refused_by`): what makes it switch protocol today.
    pub refused: bool,
    pub bytes: u64,
    pub ms: u64,
    pub error: Option<String>,
    /// Header names left out of this request because reqwest refused their values.
    pub unsent: Vec<String>,
}

impl ConnAnswer {
    fn new(client: &'static str) -> Self {
        ConnAnswer {
            client,
            status: None,
            protocol: None,
            server: None,
            cf_ray: false,
            content_type: None,
            location_host: None,
            block_page: false,
            refused: false,
            bytes: 0,
            ms: 0,
            error: None,
            unsent: Vec::new(),
        }
    }
}

/// A Cloudflare block or challenge page: Cloudflare's own server, an HTML answer, and either an error status or one of
/// the markers Cloudflare's challenge and block pages carry. A site's own HTML page behind Cloudflare has none of them.
pub(crate) fn block_page(status: u16, server: &str, content_type: &str, body: &[u8]) -> bool {
    if !server.trim().eq_ignore_ascii_case("cloudflare") || !content_type.to_ascii_lowercase().contains("text/html") {
        return false;
    }
    if status >= 400 {
        return true;
    }
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    ["cf-chl", "challenge-platform", "cf-error-details", "attention required! | cloudflare", "<title>just a moment"]
        .iter()
        .any(|m| text.contains(m))
}

/// The cause of a failed request in words a log can keep: the error and its sources, without the link.
fn error_text(e: reqwest::Error) -> String {
    let lead = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "couldn't connect"
    } else {
        "the request failed"
    };
    let mut parts = vec![lead.to_string()];
    let e = e.without_url();
    let mut src: Option<&dyn std::error::Error> = std::error::Error::source(&e);
    while let Some(s) = src {
        parts.push(s.to_string());
        src = s.source();
    }
    parts.join(": ").chars().take(300).collect()
}

/// Sends one GET with `headers` and reads at most `FIRST_BYTES` of the answer. Never follows a redirect: the
/// downloader's clients return a 3xx as it is.
async fn send_one(name: &'static str, c: &reqwest::Client, url: &reqwest::Url, headers: &[(String, String)]) -> ConnAnswer {
    let start = Instant::now();
    let mut a = ConnAnswer::new(name);
    let mut b = c.get(url.clone());
    for (k, v) in headers {
        // `test_connection` already left out every value reqwest refuses.
        if let Ok(v) = HeaderValue::from_str(v) {
            b = b.header(k.as_str(), v);
        }
    }
    let mut resp = match tokio::time::timeout(ONE_TRY, b.send()).await {
        Err(_) => {
            a.error = Some("no answer in 20 seconds".into());
            a.ms = start.elapsed().as_millis() as u64;
            return a;
        }
        Ok(Err(e)) => {
            a.error = Some(error_text(e));
            a.ms = start.elapsed().as_millis() as u64;
            return a;
        }
        Ok(Ok(r)) => r,
    };
    let status = resp.status().as_u16();
    {
        let h = resp.headers();
        let text = |n: reqwest::header::HeaderName| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
        a.server = text(SERVER);
        a.content_type = text(CONTENT_TYPE);
        a.location_host = text(LOCATION).and_then(|l| url.join(&l).ok()).and_then(|u| u.host_str().map(str::to_string));
        a.cf_ray = h.contains_key("cf-ray");
        a.refused = refused_by(status, h);
    }
    a.status = Some(status);
    a.protocol = Some(
        match resp.version() {
            reqwest::Version::HTTP_2 => "h2",
            reqwest::Version::HTTP_3 => "h3",
            reqwest::Version::HTTP_10 => "http/1.0",
            _ => "http/1.1",
        }
        .to_string(),
    );
    let mut body: Vec<u8> = Vec::new();
    let mut error = None;
    let read = async {
        while (body.len() as u64) < FIRST_BYTES {
            match resp.chunk().await {
                Ok(Some(c)) => body.extend_from_slice(&c),
                Ok(None) => break,
                Err(e) => {
                    error = Some(error_text(e));
                    break;
                }
            }
        }
    };
    if tokio::time::timeout(ONE_TRY, read).await.is_err() {
        error = Some("the body stopped".into());
    }
    a.error = error;
    a.bytes = body.len() as u64;
    a.block_page = block_page(status, a.server.as_deref().unwrap_or(""), a.content_type.as_deref().unwrap_or(""), &body);
    a.ms = start.elapsed().as_millis() as u64;
    a
}

impl Downloads {
    /// The connection test: `url` with `options` (the headers a download of it gets), sent once over HTTP/1.1 and once
    /// offering HTTP/2, through the same client, proxy and local-network rules a download uses. The first
    /// `FIRST_BYTES` are asked for with `Range`. A stream's playlist carries the page's `Origin`, as every request of a
    /// stream does (`stream::fetch`); a file's first request never does.
    pub async fn test_connection(&self, url: &str, options_json: &str) -> Result<ConnTest, EngineError> {
        let opts = parse_options(options_json)?;
        let (clean, _auth) = parse_http_url(url)?;
        if self.network_blocked() {
            return Err(EngineError::new(ErrorCode::Blocked, BLOCKED_MSG));
        }
        let (client, _) = self.scoped_client(clean.as_str(), opts.allow_lan).await?;
        let h = opts.headers.unwrap_or_default();
        let link = LinkHeaders::from_options(&h);
        let mut headers: Vec<(String, String)> = vec![
            ("Accept-Encoding".into(), "identity".into()),
            ("Range".into(), format!("bytes=0-{}", FIRST_BYTES - 1)),
        ];
        if let Some(v) = &link.user_agent {
            headers.push(("User-Agent".into(), v.clone()));
        }
        if let Some(v) = &link.referer {
            headers.push(("Referer".into(), v.clone()));
        }
        if let Some(v) = &h.origin {
            headers.push(("Origin".into(), v.clone()));
        }
        if let Some(v) = link.cookie_for_url(clean.as_str()) {
            headers.push(("Cookie".into(), v.to_string()));
        }
        // A value reqwest won't send (a control character, say) is reported by name and left out for all four clients.
        let (headers, refused): (Vec<_>, Vec<_>) = headers.into_iter().partition(|(_, v)| HeaderValue::from_str(v).is_ok());
        let unsent: Vec<String> = refused.into_iter().map(|(k, _)| k).collect();
        let mut results = Vec::new();
        for (name, proto) in [("maglev_h1", Proto::H1), ("maglev_h2", Proto::H2)] {
            let mut a = match client.of(proto) {
                Some(c) => send_one(name, c, &clean, &headers).await,
                None => {
                    let mut a = ConnAnswer::new(name);
                    a.error = Some("couldn't build this client".into());
                    a
                }
            };
            a.unsent = unsent.clone();
            results.push(a);
        }
        let proxy = self.proxy.lock().clone();
        Ok(ConnTest { url: clean.to_string(), headers, proxy, unsent, results })
    }
}
