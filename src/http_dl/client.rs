//! The download client: HTTP/1.1 first, and the other protocol once when a host refuses.
//!
//! Hosts disagree on HTTP versions. Some CDNs answer 403 to every HTTP/1.1 request and serve only HTTP/2; others
//! (Cloudflare in front of some sites) refuse an HTTP/2 client that isn't a browser and serve HTTP/1.1. So every
//! request starts over HTTP/1.1, as Maglev always did, and a refusal (`refused`) over https is asked once more over
//! the other protocol. When `redirect::send_following` is about to retry a refusal with `Origin`, the first try is
//! not switched (`execute_with`): the retry with `Origin` is, so a refusal costs at most three requests. When that answer is not a refusal, the host (name and port) is remembered and its later requests
//! start on that protocol, both ways. The memory belongs to the client and is shared by every client `fresh` makes
//! from it, so all parts and lanes of a download (and other downloads on the same client) learn it at once.
//!
//! The HTTP/2 client offers both `h2` and `http/1.1` in the TLS handshake (ALPN) and lets the server pick; it never
//! assumes HTTP/2 without that handshake. Plain http stays HTTP/1.1. One client keeps one HTTP/2 connection per host,
//! so each part of a split file and each lane of a stream takes a client of its own (`fresh`).
//!
//! API checked against reqwest 0.13 (docs.rs/reqwest/0.13): `ClientBuilder::http1_only`, `Client::{get, execute}`,
//! `Request::try_clone`, `Response::{status, headers}`; ALPN `h2` + `http/1.1` with the `http2` feature.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use reqwest::header::{CONTENT_TYPE, RETRY_AFTER, SERVER};
use reqwest::{IntoUrl, Request, RequestBuilder, Response, Url};
use tracing::info;

/// The protocol a request starts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    /// HTTP/1.1 only (ALPN `http/1.1`).
    H1,
    /// HTTP/2 when the server picks it (ALPN `h2`, then `http/1.1`).
    H2,
}

impl Proto {
    fn other(self) -> Proto {
        match self {
            Proto::H1 => Proto::H2,
            Proto::H2 => Proto::H1,
        }
    }
}

type Build = Arc<dyn Fn(Proto) -> Result<reqwest::Client, String> + Send + Sync>;

/// Hosts remembered at most; past this the memory starts again (every host then starts on HTTP/1.1 again).
const MEMO_MAX: usize = 256;

/// The download client. Cheap to clone; clones share connections and the protocol memory.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    h1: reqwest::Client,
    /// Built on first use: most hosts never need it.
    h2: OnceLock<Option<reqwest::Client>>,
    /// `None` for a plain client (tests): no fallback, everything over `h1`.
    build: Option<Build>,
    memo: Arc<Mutex<HashMap<String, Proto>>>,
    /// Tests only: also try the other client over plain http, where both speak HTTP/1.1.
    any_scheme: bool,
}

impl Client {
    /// A client with no fallback: every request goes through `c`.
    pub fn plain(c: reqwest::Client) -> Client {
        Client {
            inner: Arc::new(Inner {
                h1: c,
                h2: OnceLock::new(),
                build: None,
                memo: Arc::default(),
                any_scheme: false,
            }),
        }
    }

    #[cfg(test)]
    #[allow(clippy::new_without_default)]
    pub fn new() -> Client {
        Client::plain(reqwest::Client::new())
    }

    /// A client whose two protocols `build` makes (`Proto::H1` must be HTTP/1.1 only).
    pub fn build(build: impl Fn(Proto) -> Result<reqwest::Client, String> + Send + Sync + 'static) -> Result<Client, String> {
        Client::build_with(Arc::new(build), Arc::default(), false)
    }

    /// The same as `build`, but the other protocol is tried over plain http too, so a test server can play both.
    #[cfg(test)]
    pub fn build_any_scheme(
        build: impl Fn(Proto) -> Result<reqwest::Client, String> + Send + Sync + 'static,
    ) -> Result<Client, String> {
        Client::build_with(Arc::new(build), Arc::default(), true)
    }

    fn build_with(build: Build, memo: Arc<Mutex<HashMap<String, Proto>>>, any_scheme: bool) -> Result<Client, String> {
        let h1 = build(Proto::H1)?;
        Ok(Client { inner: Arc::new(Inner { h1, h2: OnceLock::new(), build: Some(build), memo, any_scheme }) })
    }

    /// A client with connections of its own and the same protocol memory: one per part or stream lane, so they never
    /// share one HTTP/2 connection. A plain client is returned as it is.
    pub fn fresh(&self) -> Result<Client, String> {
        match &self.inner.build {
            Some(b) => Client::build_with(b.clone(), self.inner.memo.clone(), self.inner.any_scheme),
            None => Ok(self.clone()),
        }
    }

    /// A request to send with `execute` (or `redirect::send_following`).
    pub fn get<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.inner.h1.get(url)
    }

    /// The client of one protocol. `None` when the HTTP/2 client can't be built.
    pub(crate) fn of(&self, proto: Proto) -> Option<&reqwest::Client> {
        match proto {
            Proto::H1 => Some(&self.inner.h1),
            Proto::H2 => {
                let b = self.inner.build.as_ref()?;
                self.inner.h2.get_or_init(|| b(Proto::H2).ok()).as_ref()
            }
        }
    }

    /// The protocol a request to `url` starts on: the remembered one, else HTTP/1.1.
    pub(crate) fn first_proto(&self, url: &Url) -> Proto {
        self.inner.memo.lock().get(&host_key(url)).copied().unwrap_or(Proto::H1)
    }

    /// Sends one request (no redirect is followed). Over https a refused answer is asked once more over the other
    /// protocol; when that one isn't refused it is the answer and the host is remembered on that protocol. Otherwise
    /// the first answer stands. A request that fails to send is not tried again here.
    pub async fn execute(&self, req: Request) -> reqwest::Result<Response> {
        self.execute_with(req, true).await
    }

    /// `execute` with the switch to the other protocol on or off. Off still starts on the remembered protocol; the
    /// caller turns it off when a retry of its own (with `Origin`) is about to follow a refusal, so one refusal never
    /// costs both retries on top of each other.
    pub async fn execute_with(&self, req: Request, switch: bool) -> reqwest::Result<Response> {
        let url = req.url().clone();
        let can_switch = self.inner.build.is_some() && (self.inner.any_scheme || url.scheme() == "https");
        if !can_switch {
            return self.inner.h1.execute(req).await;
        }
        let first = self.first_proto(&url);
        if !switch {
            return match self.of(first) {
                Some(c) => c.execute(req).await,
                None => self.inner.h1.execute(req).await,
            };
        }
        let again = req.try_clone();
        let resp = match self.of(first) {
            Some(c) => c.execute(req).await?,
            None => self.inner.h1.execute(req).await?,
        };
        if !refused(&resp) {
            return Ok(resp);
        }
        let other = first.other();
        let (Some(again), Some(c)) = (again, self.of(other)) else { return Ok(resp) };
        let status = resp.status().as_u16();
        match c.execute(again).await {
            Ok(r) if !refused(&r) => {
                info!("{} refused {:?} ({}); {:?} answered {}", host_key(&url), first, status, other, r.status().as_u16());
                let mut memo = self.inner.memo.lock();
                if memo.len() >= MEMO_MAX {
                    memo.clear();
                }
                memo.insert(host_key(&url), other);
                Ok(r)
            }
            _ => Ok(resp),
        }
    }
}

fn host_key(url: &Url) -> String {
    format!("{}:{}", url.host_str().unwrap_or("").to_ascii_lowercase(), url.port_or_known_default().unwrap_or(0))
}

/// An answer that may be the protocol's fault: any 403, or a Cloudflare 503 page (`Server: cloudflare`, HTML, no
/// `Retry-After`). Cloudflare puts `CF-Ray` on every answer it passes on, so a `CF-Ray` alone proves nothing: a 503 page
/// with `Retry-After`, or from the site itself, is about the load. A 404, 410, 416, 429 or 400 is about the link.
pub(crate) fn refused(resp: &Response) -> bool {
    refused_by(resp.status().as_u16(), resp.headers())
}

pub(crate) fn refused_by(status: u16, h: &reqwest::header::HeaderMap) -> bool {
    match status {
        403 => true,
        503 => {
            let text =
                |v: Option<&reqwest::header::HeaderValue>| v.and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
            text(h.get(SERVER)).trim() == "cloudflare"
                && !h.contains_key(RETRY_AFTER)
                && text(h.get(CONTENT_TYPE)).contains("text/html")
        }
        _ => false,
    }
}
