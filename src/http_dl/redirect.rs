//! Redirects for every request a download makes.
//!
//! The client's own policy never follows a redirect (`driver::build_client`): it refuses a hop onto the local network
//! and otherwise hands the 3xx answer back. `send_following` follows it here, so each hop carries the `Cookie` picked
//! for that hop's own host and the old host's cookie, and its sign-in details, never go along. `User-Agent`,
//! `Referer` and `Range` stay as they were. `Origin` stays only while the hop keeps the same origin (scheme, host
//! and port): a browser's own media or file request carries no `Origin`, and a server behind a redirect to another
//! host may refuse a request that has one, so it never goes to a new origin. At most `MAX_HOPS` hops, and https to
//! http is refused.
//!
//! Dropping `Origin` is a guess about what a server wants, so it has a safety net, each part used once per request
//! and never looped: a hop that dropped `Origin` and is answered 400 or 403 is sent again with it; and a request
//! that was sent without it (a direct file, see `CookiePicker::origin`) and ends in 400, 401 or 403 is sent again
//! with it from the start. A server that needs `Origin` keeps working, and one that rejects it works too.
//!
//! API checked against reqwest 0.13 (docs.rs/reqwest/0.13): `Client::execute`, `RequestBuilder::build`,
//! `Request::{new, url, method, headers, headers_mut}`, `Response::{status, headers}`.

use std::fmt;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, COOKIE, LOCATION, ORIGIN, PROXY_AUTHORIZATION};
use reqwest::{Method, Request, StatusCode, Url};

use super::client::Client;
use super::stream::fetch::{host_lower, pick_cookie};
use tracing::info;

/// How many redirects one request may follow.
pub const MAX_HOPS: usize = 10;

/// Why a request could not be sent or followed.
#[derive(Debug)]
pub enum SendError {
    /// reqwest could not send it (DNS, connect, TLS, or the client's local-network refusal). The source says which.
    Http(reqwest::Error),
    /// More than `MAX_HOPS` redirects.
    TooManyHops,
    /// A redirect from https to http.
    Downgrade,
    /// A `Location` that is not a http(s) link.
    BadLocation,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::Http(_) => f.write_str("the request could not be sent"),
            SendError::TooManyHops => f.write_str("too many redirects"),
            SendError::Downgrade => f.write_str("redirect from https to http"),
            SendError::BadLocation => f.write_str("redirect to a link that is not http or https"),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SendError::Http(e) => Some(e),
            _ => None,
        }
    }
}

/// Which cookie goes to which host: the `Cookies` entries of the in-app browser jar (longest domain match), else the
/// link's own `Cookie` when the host is the host of the link the user gave.
#[derive(Debug, Clone, Default)]
pub struct CookiePicker {
    pub host_cookies: Vec<(String, String)>,
    pub link_cookie: Option<String>,
    pub link_host: String,
    /// The `Origin` the page would send. Direct file requests go out without it; it is added only on the one retry
    /// after a 400, 401 or 403. `None` for streams, which send it from the first request.
    pub origin: Option<HeaderValue>,
}

impl CookiePicker {
    /// The same picker with the retry `Origin` set (ignored when it is not a valid header value).
    pub fn with_origin(mut self, origin: Option<&str>) -> Self {
        self.origin = origin.and_then(|o| HeaderValue::from_str(o).ok());
        self
    }

    pub fn for_host(&self, host: &str) -> Option<HeaderValue> {
        pick_cookie(&self.host_cookies, self.link_cookie.as_deref(), &self.link_host, host)
            .and_then(|c| HeaderValue::from_str(c).ok())
    }

    /// A picker for a link: `link_host` comes from its URL.
    pub fn for_link(link_url: &str, link_cookie: Option<&str>, host_cookies: &[(String, String)]) -> Self {
        Self {
            host_cookies: host_cookies.to_vec(),
            link_cookie: link_cookie.map(str::to_string),
            link_host: host_lower(link_url),
            origin: None,
        }
    }
}

/// The method of the next hop: 303 is always a GET (a HEAD stays a HEAD); 301 and 302 turn a POST into a GET;
/// 307 and 308 keep the method.
pub fn hop_method(status: StatusCode, method: &Method) -> Method {
    match status.as_u16() {
        303 if *method != Method::HEAD => Method::GET,
        301 | 302 if *method == Method::POST => Method::GET,
        _ => method.clone(),
    }
}

/// True for the answers that carry a hop.
fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

/// The headers of the next hop: everything the last request had, except that the old host's cookie never goes along
/// (the new host's own cookie is picked), sign-in details stay on the host they were given for, and `Origin` stays
/// on the origin it was sent to (same scheme, host and port).
pub fn hop_headers(prev: &HeaderMap, from: &Url, to: &Url, picker: &CookiePicker) -> HeaderMap {
    let mut h = prev.clone();
    h.remove(COOKIE);
    let same_origin = from.host_str() == to.host_str() && from.port_or_known_default() == to.port_or_known_default();
    if !same_origin {
        h.remove(AUTHORIZATION);
        h.remove(PROXY_AUTHORIZATION);
    }
    if !(same_origin && from.scheme() == to.scheme()) {
        h.remove(ORIGIN);
    }
    if let Some(c) = picker.for_host(&to.host_str().unwrap_or("").to_ascii_lowercase()) {
        h.insert(COOKIE, c);
    }
    h
}

/// The request for the next hop, or `Ok(None)` when `status` is not a redirect with a `Location`.
pub fn next_request(
    status: StatusCode,
    location: Option<&str>,
    prev: &Request,
    hops_so_far: usize,
    picker: &CookiePicker,
) -> Result<Option<Request>, SendError> {
    let Some(loc) = location.filter(|_| is_redirect(status)) else {
        return Ok(None);
    };
    if hops_so_far >= MAX_HOPS {
        return Err(SendError::TooManyHops);
    }
    // A relative `Location` is resolved against the URL that answered.
    let next = prev.url().join(loc.trim()).map_err(|_| SendError::BadLocation)?;
    if next.scheme() != "http" && next.scheme() != "https" {
        return Err(SendError::BadLocation);
    }
    if prev.url().scheme() == "https" && next.scheme() == "http" {
        return Err(SendError::Downgrade);
    }
    let method = hop_method(status, prev.method());
    let headers = hop_headers(prev.headers(), prev.url(), &next, picker);
    let mut req = Request::new(method, next);
    *req.headers_mut() = headers;
    Ok(Some(req))
}

/// Sends `first` and follows its redirects by hand (see the module docs). The final response is the last hop's, so
/// `Response::url()` is the last hop's link. With `picker.origin` set, a first try that ends in 400, 401 or 403 is
/// repeated once with that `Origin`. A refusal is asked again over the other HTTP version (`Client::execute`) only on
/// the try that has no `Origin` retry after it, so the two retries never stack: a refused request costs at most
/// three requests (without `Origin`, with it, with it over the other version), and two without a picker `Origin`.
/// So a host that serves only HTTP/2 and also refuses a foreign `Origin` fails after those three.
pub async fn send_following(
    client: &Client,
    first: reqwest::RequestBuilder,
    picker: &CookiePicker,
) -> Result<reqwest::Response, SendError> {
    let with_origin = match (&picker.origin, first.try_clone()) {
        (Some(o), Some(b)) => Some(b.header(ORIGIN, o.clone())),
        _ => None,
    };
    let Some(retry) = with_origin else { return follow(client, first, picker, true).await };
    let again = first.try_clone();
    let resp = follow(client, first, picker, false).await?;
    if matches!(resp.status().as_u16(), 400 | 401 | 403) {
        info!("download request answered {} without Origin; one retry with it", resp.status().as_u16());
        return follow(client, retry, picker, true).await;
    }
    // A refusal the `Origin` retry doesn't take (a Cloudflare 503 page) is sent once more with the switch on, so it
    // still reaches the other HTTP version. Still at most three requests.
    if let (true, Some(again)) = (crate::http_dl::client::refused(&resp), again) {
        return follow(client, again, picker, true).await;
    }
    Ok(resp)
}

/// The redirect loop. A hop that dropped `Origin` and is answered 400 or 403 is sent once more with it. `switch`: a
/// refusal may be asked again over the other HTTP version, on the last try of each hop only.
async fn follow(
    client: &Client,
    first: reqwest::RequestBuilder,
    picker: &CookiePicker,
    switch: bool,
) -> Result<reqwest::Response, SendError> {
    let mut req = first.build().map_err(SendError::Http)?;
    let mut hops = 0usize;
    // The same hop with `Origin` put back, for the one retry.
    let mut alt: Option<Request> = None;
    loop {
        // Kept for the next hop; the request itself is consumed by `execute`. Our requests have no body.
        let mut sent = copy_of(&req);
        let mut resp = client.execute_with(req, switch && alt.is_none()).await.map_err(SendError::Http)?;
        if let Some(a) = alt.take() {
            if matches!(resp.status().as_u16(), 400 | 403) {
                info!("redirect to {} answered {} without Origin; one retry with it", host_lower(a.url().as_str()), resp.status().as_u16());
                sent = copy_of(&a);
                resp = client.execute_with(a, switch).await.map_err(SendError::Http)?;
            }
        }
        let location = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
        match next_request(resp.status(), location.as_deref(), &sent, hops, picker)? {
            Some(next) => {
                alt = match sent.headers().get(ORIGIN) {
                    Some(o) if next.headers().get(ORIGIN).is_none() => {
                        let mut a = copy_of(&next);
                        a.headers_mut().insert(ORIGIN, o.clone());
                        Some(a)
                    }
                    _ => None,
                };
                req = next;
                hops += 1;
            }
            None => return Ok(resp),
        }
    }
}

fn copy_of(r: &Request) -> Request {
    let mut c = Request::new(r.method().clone(), r.url().clone());
    *c.headers_mut() = r.headers().clone();
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{ORIGIN, RANGE, REFERER, USER_AGENT};

    fn picker() -> CookiePicker {
        CookiePicker::for_link(
            "https://page.test/v/1",
            Some("sid=1"),
            &[("cdn.test".to_string(), "c=1".to_string())],
        )
    }

    fn get(url: &str) -> Request {
        let mut r = Request::new(Method::GET, Url::parse(url).unwrap());
        let h = r.headers_mut();
        h.insert(COOKIE, HeaderValue::from_static("sid=1"));
        h.insert(USER_AGENT, HeaderValue::from_static("UA"));
        h.insert(REFERER, HeaderValue::from_static("https://page.test/v/1"));
        h.insert(ORIGIN, HeaderValue::from_static("https://page.test"));
        h.insert(RANGE, HeaderValue::from_static("bytes=5-"));
        h.insert(AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        r
    }

    fn step(prev: &Request, status: u16, loc: &str, hops: usize) -> Result<Option<Request>, SendError> {
        next_request(StatusCode::from_u16(status).unwrap(), Some(loc), prev, hops, &picker())
    }

    fn cookie(r: &Request) -> Option<String> {
        r.headers().get(COOKIE).map(|v| v.to_str().unwrap().to_string())
    }

    #[test]
    fn each_hop_carries_the_cookie_of_its_own_host_and_never_the_old_one() {
        let first = get("https://page.test/v/1");
        let second = step(&first, 302, "https://cdn.test/f", 0).unwrap().unwrap();
        assert_eq!(cookie(&second).as_deref(), Some("c=1"));
        assert!(second.headers().get(AUTHORIZATION).is_none());
        // The next host has no entry: no cookie at all, not the first host's and not the CDN's.
        let third = step(&second, 302, "https://seg.cdn.test/f", 1).unwrap().unwrap();
        assert_eq!(cookie(&third).as_deref(), Some("c=1"));
        let fourth = step(&third, 302, "https://other.test/f", 2).unwrap().unwrap();
        assert_eq!(cookie(&fourth), None);
        // Back on the link's host: its own cookie again.
        let back = step(&fourth, 302, "https://page.test/x", 3).unwrap().unwrap();
        assert_eq!(cookie(&back).as_deref(), Some("sid=1"));
    }

    #[test]
    fn a_read_cookie_for_one_host_stays_on_it_and_a_site_cookie_follows_a_hop_to_a_sibling() {
        // What Kotlin's `ReadCookies` sends for a link from a video-site read: an entry for the link's host, and one for the
        // site only when a cookie was set for the whole site (a Domain with a leading dot).
        let link = "https://v16.cdn.site.test/v.mp4";
        let host_only = CookiePicker::for_link(link, None, &[("v16.cdn.site.test".to_string(), "tok=1".to_string())]);
        let first = Request::new(Method::GET, Url::parse(link).unwrap());
        let sibling = next_request(StatusCode::FOUND, Some("https://v19.cdn.site.test/v.mp4"), &first, 0, &host_only).unwrap().unwrap();
        assert_eq!(cookie(&sibling), None, "a one-host cookie went to a sibling host");
        let site_wide = CookiePicker::for_link(
            link,
            None,
            &[("v16.cdn.site.test".to_string(), "tok=1; site=1".to_string()), ("site.test".to_string(), "site=1".to_string())],
        );
        let sibling = next_request(StatusCode::FOUND, Some("https://v19.cdn.site.test/v.mp4"), &first, 0, &site_wide).unwrap().unwrap();
        assert_eq!(cookie(&sibling).as_deref(), Some("site=1"));
        let away = next_request(StatusCode::FOUND, Some("https://other.test/v.mp4"), &first, 0, &site_wide).unwrap().unwrap();
        assert_eq!(cookie(&away), None);
    }

    #[test]
    fn a_lookalike_host_gets_no_cookie() {
        let first = get("https://page.test/v/1");
        let next = step(&first, 302, "https://evilcdn.test/f", 0).unwrap().unwrap();
        assert_eq!(cookie(&next), None);
    }

    #[test]
    fn user_agent_referer_and_range_stay_on_another_host() {
        let first = get("https://page.test/v/1");
        let next = step(&first, 307, "https://cdn.test/f", 0).unwrap().unwrap();
        assert_eq!(next.headers().get(USER_AGENT).unwrap(), "UA");
        assert_eq!(next.headers().get(REFERER).unwrap(), "https://page.test/v/1");
        assert_eq!(next.headers().get(RANGE).unwrap(), "bytes=5-");
    }

    #[test]
    fn origin_never_goes_to_another_host_port_or_scheme() {
        let first = get("https://page.test/v/1");
        for loc in ["https://cdn.test/f", "https://sub.page.test/f", "https://page.test:8443/f", "//cdn.test/z"] {
            let next = step(&first, 302, loc, 0).unwrap().unwrap();
            assert!(next.headers().get(ORIGIN).is_none(), "{loc}");
        }
        // http to https on the same host is a new origin too.
        let plain = get("http://page.test/v/1");
        let up = step(&plain, 301, "https://page.test/v/1", 0).unwrap().unwrap();
        assert!(up.headers().get(ORIGIN).is_none());
        // Once dropped it stays dropped, also on a hop back to the first host.
        let away = step(&first, 302, "https://cdn.test/f", 0).unwrap().unwrap();
        let back = step(&away, 302, "https://page.test/x", 1).unwrap().unwrap();
        assert!(back.headers().get(ORIGIN).is_none());
    }

    #[test]
    fn origin_stays_on_a_same_origin_hop() {
        let first = get("https://page.test/v/1");
        let next = step(&first, 302, "/other", 0).unwrap().unwrap();
        assert_eq!(next.headers().get(ORIGIN).unwrap(), "https://page.test");
    }

    #[test]
    fn cookie_and_sign_in_are_still_dropped_on_another_host() {
        let first = get("https://page.test/v/1");
        let next = step(&first, 302, "https://other.test/f", 0).unwrap().unwrap();
        assert!(next.headers().get(COOKIE).is_none());
        assert!(next.headers().get(AUTHORIZATION).is_none());
    }

    #[test]
    fn the_sign_in_stays_on_a_same_origin_hop() {
        let first = get("https://page.test/v/1");
        let next = step(&first, 302, "/other", 0).unwrap().unwrap();
        assert_eq!(next.url().as_str(), "https://page.test/other");
        assert!(next.headers().get(AUTHORIZATION).is_some());
        assert_eq!(cookie(&next).as_deref(), Some("sid=1"));
    }

    #[test]
    fn a_relative_location_is_resolved_against_the_answering_url() {
        let first = get("https://page.test/a/b/c");
        assert_eq!(step(&first, 301, "d", 0).unwrap().unwrap().url().as_str(), "https://page.test/a/b/d");
        assert_eq!(step(&first, 301, "../x?y=1", 0).unwrap().unwrap().url().as_str(), "https://page.test/a/x?y=1");
        assert_eq!(step(&first, 301, "//cdn.test/z", 0).unwrap().unwrap().url().as_str(), "https://cdn.test/z");
    }

    #[test]
    fn the_cap_is_ten_hops() {
        let first = get("https://page.test/v/1");
        assert!(step(&first, 302, "/n", MAX_HOPS - 1).unwrap().is_some());
        assert!(matches!(step(&first, 302, "/n", MAX_HOPS), Err(SendError::TooManyHops)));
    }

    #[test]
    fn https_to_http_and_odd_schemes_are_refused() {
        let first = get("https://page.test/v/1");
        assert!(matches!(step(&first, 302, "http://cdn.test/f", 0), Err(SendError::Downgrade)));
        assert!(matches!(step(&first, 302, "ftp://cdn.test/f", 0), Err(SendError::BadLocation)));
        let plain = get("http://page.test/v/1");
        assert!(step(&plain, 302, "https://cdn.test/f", 0).unwrap().is_some());
    }

    #[test]
    fn only_a_redirect_with_a_location_is_followed() {
        let first = get("https://page.test/v/1");
        assert!(step(&first, 200, "/x", 0).unwrap().is_none());
        assert!(step(&first, 304, "/x", 0).unwrap().is_none());
        assert!(next_request(StatusCode::FOUND, None, &first, 0, &picker()).unwrap().is_none());
    }

    #[test]
    fn methods_follow_the_status() {
        assert_eq!(hop_method(StatusCode::SEE_OTHER, &Method::POST), Method::GET);
        assert_eq!(hop_method(StatusCode::SEE_OTHER, &Method::GET), Method::GET);
        assert_eq!(hop_method(StatusCode::SEE_OTHER, &Method::HEAD), Method::HEAD);
        assert_eq!(hop_method(StatusCode::FOUND, &Method::POST), Method::GET);
        assert_eq!(hop_method(StatusCode::MOVED_PERMANENTLY, &Method::POST), Method::GET);
        assert_eq!(hop_method(StatusCode::TEMPORARY_REDIRECT, &Method::POST), Method::POST);
        assert_eq!(hop_method(StatusCode::PERMANENT_REDIRECT, &Method::GET), Method::GET);
        let first = get("https://page.test/v/1");
        assert_eq!(step(&first, 303, "https://cdn.test/f", 0).unwrap().unwrap().method(), Method::GET);
    }
}

/// The same code over real sockets, through the client the downloads use (`driver::build_client`): the client's policy
/// only refuses the local network, and `send_following` does the following.
#[cfg(test)]
mod wire {
    use super::*;
    use reqwest::header::ORIGIN;
    use crate::http_dl::driver::build_client;
    use crate::http_dl::rules::LanScope;
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// What a test server saw of one request.
    #[derive(Debug, Clone)]
    struct Seen {
        cookie: Option<String>,
        origin: Option<String>,
    }

    type Log = Arc<Mutex<Vec<Seen>>>;

    fn redirect_to(status: &str, loc: &str) -> String {
        format!("HTTP/1.1 {status}\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    fn ok(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    /// A server on 127.0.0.1 answering each request with `handler(path, cookie)`.
    async fn serve(handler: impl Fn(&str, Option<&str>) -> String + Send + Sync + 'static) -> (u16, Log) {
        serve_with_origin(move |path, cookie, _| handler(path, cookie)).await
    }

    /// The same, with the request's `Origin` header passed to the handler too.
    async fn serve_with_origin(
        handler: impl Fn(&str, Option<&str>, Option<&str>) -> String + Send + Sync + 'static,
    ) -> (u16, Log) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let (log2, handler) = (log.clone(), Arc::new(handler));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let (log, handler) = (log2.clone(), handler.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                    let cookie = text.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim().eq_ignore_ascii_case("cookie").then(|| v.trim().to_string())
                    });
                    let origin = text.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim().eq_ignore_ascii_case("origin").then(|| v.trim().to_string())
                    });
                    log.lock().push(Seen { cookie: cookie.clone(), origin: origin.clone() });
                    let _ = sock.write_all(handler(&path, cookie.as_deref(), origin.as_deref()).as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (port, log)
    }

    fn picker(entries: &[(&str, &str)]) -> CookiePicker {
        let hc: Vec<(String, String)> = entries.iter().map(|(h, c)| (h.to_string(), c.to_string())).collect();
        CookiePicker::for_link("http://127.0.0.1/", Some("sid=1"), &hc)
    }

    fn chain_says(e: &(dyn std::error::Error + 'static), needle: &str) -> bool {
        let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
        while let Some(x) = cur {
            if x.to_string().contains(needle) {
                return true;
            }
            cur = x.source();
        }
        false
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_second_host_gets_its_own_cookie_and_never_the_first_hosts() {
        // "Host" one is 127.0.0.1, "host" two is localhost (another name, so another cookie).
        let (pb, log_b) =
            serve(|_, c| if c == Some("c=1") { ok("hello") } else { redirect_to("403 Forbidden", "/") }).await;
        let (pa, log_a) = serve(move |_, _| redirect_to("303 See Other", &format!("http://localhost:{pb}/real.bin"))).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/f")).header(COOKIE, "sid=1");
        let resp = send_following(&client, first, &picker(&[("localhost", "c=1")])).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        // final_url is the last hop.
        assert_eq!(resp.url().as_str(), format!("http://localhost:{pb}/real.bin"));
        assert_eq!(resp.text().await.unwrap(), "hello");
        assert_eq!(log_a.lock()[0].cookie.as_deref(), Some("sid=1"));
        let seen = log_b.lock();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].cookie.as_deref(), Some("c=1"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redirect_to_a_server_that_refuses_origin_succeeds() {
        // The second server answers 400 to any request that carries `Origin`, like a CDN that rejects a cross-site
        // media request. "localhost" is another host than 127.0.0.1, so the hop changes origin.
        let (pb, log_b) = serve_with_origin(|_, _, o| {
            if o.is_some() {
                "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            } else {
                ok("media")
            }
        })
        .await;
        let (pa, log_a) = serve(move |_, _| redirect_to("302 Found", &format!("http://localhost:{pb}/v.mp4"))).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/f")).header(ORIGIN, "http://127.0.0.1");
        let resp = send_following(&client, first, &picker(&[])).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.text().await.unwrap(), "media");
        assert_eq!(log_a.lock()[0].origin.as_deref(), Some("http://127.0.0.1"));
        assert_eq!(log_b.lock()[0].origin, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_that_needs_origin_is_retried_once_with_it_after_a_hop_dropped_it() {
        let (pb, log_b) = serve_with_origin(|_, _, o| {
            if o.is_none() {
                "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            } else {
                ok("media")
            }
        })
        .await;
        let (pa, _) = serve(move |_, _| redirect_to("302 Found", &format!("http://localhost:{pb}/v.mp4"))).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/f")).header(ORIGIN, "http://127.0.0.1");
        let resp = send_following(&client, first, &picker(&[])).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let seen = log_b.lock();
        assert_eq!(seen.len(), 2, "one try without, one retry with");
        assert_eq!(seen[0].origin, None);
        assert_eq!(seen[1].origin.as_deref(), Some("http://127.0.0.1"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hop_that_refuses_with_or_without_origin_is_tried_twice_and_no_more() {
        let (pb, log_b) =
            serve_with_origin(|_, _, _| "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()).await;
        let (pa, _) = serve(move |_, _| redirect_to("302 Found", &format!("http://localhost:{pb}/v.mp4"))).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/f")).header(ORIGIN, "http://127.0.0.1");
        let resp = send_following(&client, first, &picker(&[])).await.unwrap();
        assert_eq!(resp.status().as_u16(), 403);
        assert_eq!(log_b.lock().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_direct_request_refused_without_origin_is_retried_once_with_it() {
        for refusal in ["400 Bad Request", "401 Unauthorized", "403 Forbidden"] {
            let (pa, log) = serve_with_origin(move |_, _, o| {
                if o == Some("https://page.test") {
                    ok("file")
                } else {
                    format!("HTTP/1.1 {refusal}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                }
            })
            .await;
            let client = build_client(None, LanScope::LanOrigin).unwrap();
            let first = client.get(format!("http://127.0.0.1:{pa}/a.bin"));
            let p = picker(&[]).with_origin(Some("https://page.test"));
            let resp = send_following(&client, first, &p).await.unwrap();
            assert_eq!(resp.status().as_u16(), 200, "{refusal}");
            let seen = log.lock();
            assert_eq!(seen.len(), 2, "{refusal}");
            assert_eq!(seen[0].origin, None);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_direct_request_that_is_refused_either_way_is_sent_twice_and_no_more() {
        let (pa, log) =
            serve_with_origin(|_, _, _| "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/a.bin"));
        let p = picker(&[]).with_origin(Some("https://page.test"));
        let resp = send_following(&client, first, &p).await.unwrap();
        assert_eq!(resp.status().as_u16(), 403);
        assert_eq!(log.lock().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_direct_request_that_works_without_origin_is_sent_once() {
        let (pa, log) = serve_with_origin(|_, _, _| ok("file")).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/a.bin"));
        let p = picker(&[]).with_origin(Some("https://page.test"));
        send_following(&client, first, &p).await.unwrap();
        assert_eq!(log.lock().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_same_origin_redirect_keeps_origin() {
        let (pa, log) = serve_with_origin(|path, _, _| match path {
            "/a" => redirect_to("302 Found", "/b"),
            _ => ok("done"),
        })
        .await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/a")).header(ORIGIN, "http://127.0.0.1");
        send_following(&client, first, &picker(&[])).await.unwrap();
        assert_eq!(log.lock()[1].origin.as_deref(), Some("http://127.0.0.1"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_with_no_entry_gets_no_cookie_at_all() {
        let (pb, log_b) = serve(|_, _| ok("x")).await;
        let (pa, _) = serve(move |_, _| redirect_to("302 Found", &format!("http://localhost:{pb}/x"))).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/f")).header(COOKIE, "sid=1");
        send_following(&client, first, &picker(&[])).await.unwrap();
        assert_eq!(log_b.lock()[0].cookie, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_relative_location_is_followed_on_the_same_host_with_its_cookie() {
        let (pa, log) = serve(|path, _| match path {
            "/a/b" => redirect_to("301 Moved Permanently", "../c"),
            "/c" => ok("done"),
            _ => redirect_to("404 Not Found", "/"),
        })
        .await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/a/b")).header(COOKIE, "sid=1");
        let resp = send_following(&client, first, &picker(&[])).await.unwrap();
        assert_eq!(resp.url().path(), "/c");
        assert_eq!(log.lock()[1].cookie.as_deref(), Some("sid=1"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_eleventh_redirect_is_an_error() {
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        let (pa, _) = serve(move |_, _| {
            c2.fetch_add(1, Ordering::SeqCst);
            redirect_to("302 Found", "/again")
        })
        .await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let first = client.get(format!("http://127.0.0.1:{pa}/start"));
        let err = send_following(&client, first, &picker(&[])).await.unwrap_err();
        assert!(matches!(err, SendError::TooManyHops), "{err:?}");
        // The first request and ten hops.
        assert_eq!(count.load(Ordering::SeqCst), MAX_HOPS + 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ten_redirects_are_still_followed() {
        let (pa, _) = serve(|path, _| {
            let n: usize = path.trim_start_matches("/h").parse().unwrap_or(0);
            if n >= MAX_HOPS {
                ok("end")
            } else {
                redirect_to("302 Found", &format!("/h{}", n + 1))
            }
        })
        .await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let resp = send_following(&client, client.get(format!("http://127.0.0.1:{pa}/h0")), &picker(&[])).await.unwrap();
        assert_eq!(resp.url().path(), "/h10");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_redirect_onto_the_local_network_is_still_refused_from_a_public_link() {
        // The first request goes to a literal address (no lookup); what matters is the hop.
        for target in ["http://localhost:9/x", "http://192.168.1.1/x", "http://router.local/x"] {
            let t = target.to_string();
            let (pa, _) = serve(move |_, _| redirect_to("302 Found", &t)).await;
            let client = build_client(None, LanScope::Public).unwrap();
            let first = client.get(format!("http://127.0.0.1:{pa}/f"));
            let err = send_following(&client, first, &picker(&[])).await.unwrap_err();
            assert!(chain_says(&err, "redirect to a device on the local network"), "{target}: {err:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_local_link_may_redirect_locally() {
        let (pb, _) = serve(|_, _| ok("x")).await;
        let (pa, _) = serve(move |_, _| redirect_to("307 Temporary Redirect", &format!("http://localhost:{pb}/x"))).await;
        let client = build_client(None, LanScope::LanOrigin).unwrap();
        let resp = send_following(&client, client.get(format!("http://127.0.0.1:{pa}/f")), &picker(&[])).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
    }

    /// A server on 127.0.0.1 answering each request with `handler(user_agent)`; the log keeps each request's agent.
    async fn serve_by_agent(handler: impl Fn(&str) -> String + Send + Sync + 'static) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let (log2, handler) = (log.clone(), Arc::new(handler));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let (log, handler) = (log2.clone(), handler.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let agent = text
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim().eq_ignore_ascii_case("user-agent").then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    log.lock().push(agent.clone());
                    let _ = sock.write_all(handler(&agent).as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (port, log)
    }

    /// Two plain-http clients that stand for the two protocols: the server tells them apart by their agent, `h1` or
    /// `h2`. The real ones differ only in ALPN, which a plain-http test server can't see.
    fn two_protocols() -> Client {
        Client::build_any_scheme(|p| {
            let agent = if p == crate::http_dl::client::Proto::H1 { "h1" } else { "h2" };
            reqwest::Client::builder().user_agent(agent).build().map_err(|e| e.to_string())
        })
        .unwrap()
    }

    const CF_BLOCK: &str = "HTTP/1.1 403 Forbidden\r\nServer: cloudflare\r\nCF-Ray: 8f00-AMS\r\nContent-Type: text/html\r\nContent-Length: 9\r\nConnection: close\r\n\r\n<p>no</p>";

    async fn get_once(client: &Client, port: u16) -> (u16, String) {
        let resp = send_following(client, client.get(format!("http://127.0.0.1:{port}/seg.ts")), &picker(&[])).await.unwrap();
        (resp.status().as_u16(), resp.text().await.unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_that_refuses_http11_is_asked_again_over_http2_and_remembered() {
        // A CDN that answers 403 to every HTTP/1.1 request and serves HTTP/2.
        let (port, log) = serve_by_agent(|a| if a == "h2" { ok("video") } else { CF_BLOCK.to_string() }).await;
        let client = two_protocols();
        assert_eq!(get_once(&client, port).await, (200, "video".to_string()));
        assert_eq!(*log.lock(), ["h1", "h2"]);
        // The host is remembered: the next request, and a part's own client, start over HTTP/2.
        assert_eq!(get_once(&client, port).await, (200, "video".to_string()));
        assert_eq!(get_once(&client.fresh().unwrap(), port).await, (200, "video".to_string()));
        assert_eq!(*log.lock(), ["h1", "h2", "h2", "h2"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_host_that_refuses_http2_goes_back_to_http11() {
        // First the host serves only HTTP/2, then (another CDN node, say) only HTTP/1.1, like a Cloudflare site that
        // blocks an HTTP/2 client that isn't a browser.
        let h2_only = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = h2_only.clone();
        let (port, log) = serve_by_agent(move |a| {
            let wanted = if flag.load(Ordering::SeqCst) { "h2" } else { "h1" };
            if a == wanted { ok("video") } else { CF_BLOCK.to_string() }
        })
        .await;
        let client = two_protocols();
        assert_eq!(get_once(&client, port).await.0, 200);
        h2_only.store(false, Ordering::SeqCst);
        assert_eq!(get_once(&client, port).await.0, 200);
        assert_eq!(get_once(&client, port).await.0, 200);
        assert_eq!(*log.lock(), ["h1", "h2", "h2", "h1", "h1"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refusal_over_both_protocols_stands_and_nothing_is_remembered() {
        let (port, log) = serve_by_agent(|_| redirect_to("403 Forbidden", "/")).await;
        let client = two_protocols();
        assert_eq!(get_once(&client, port).await.0, 403);
        assert_eq!(get_once(&client, port).await.0, 403);
        assert_eq!(*log.lock(), ["h1", "h2", "h1", "h2"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_missing_file_or_a_busy_server_is_not_asked_again_over_the_other_protocol() {
        let (port, log) = serve_by_agent(|_| redirect_to("404 Not Found", "/")).await;
        let client = two_protocols();
        assert_eq!(get_once(&client, port).await.0, 404);
        assert_eq!(*log.lock(), ["h1"]);
        let busy = "HTTP/1.1 429 Too Many Requests\r\nServer: cloudflare\r\nContent-Type: text/html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (port, log) = serve_by_agent(move |_| busy.to_string()).await;
        assert_eq!(get_once(&client, port).await.0, 429);
        assert_eq!(*log.lock(), ["h1"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plain_http_is_never_asked_again_over_the_other_protocol() {
        // The real clients: plain http never offers HTTP/2, so asking again would only repeat the request.
        let (port, log) = serve_by_agent(|_| redirect_to("403 Forbidden", "/")).await;
        let client = Client::build(|p| {
            let agent = if p == crate::http_dl::client::Proto::H1 { "h1" } else { "h2" };
            reqwest::Client::builder().user_agent(agent).build().map_err(|e| e.to_string())
        })
        .unwrap();
        assert_eq!(get_once(&client, port).await.0, 403);
        assert_eq!(*log.lock(), ["h1"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_origin_retry_and_the_protocol_retry_never_stack() {
        // A refusal with an `Origin` retry to come: no origin over HTTP/1.1, then with it, then with it over HTTP/2.
        let (port, log) = serve_by_agent(|_| redirect_to("403 Forbidden", "/")).await;
        let client = two_protocols();
        let p = picker(&[]).with_origin(Some("https://page.test"));
        let resp = send_following(&client, client.get(format!("http://127.0.0.1:{port}/seg.ts")), &p).await.unwrap();
        assert_eq!(resp.status().as_u16(), 403);
        assert_eq!(*log.lock(), ["h1", "h1", "h2"]);
        // A host that needs HTTP/2 still gets there, on the try with `Origin`, and is remembered.
        let (port, log) = serve_by_agent(|a| if a == "h2" { ok("video") } else { CF_BLOCK.to_string() }).await;
        let resp = send_following(&client, client.get(format!("http://127.0.0.1:{port}/seg.ts")), &p).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let resp = send_following(&client, client.get(format!("http://127.0.0.1:{port}/seg.ts")), &p).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(*log.lock(), ["h1", "h1", "h2", "h2"]);
        // A Cloudflare 503 page is no case for `Origin`: the same request goes once more with the switch on.
        let cf503 = "HTTP/1.1 503 Service Unavailable\r\nServer: cloudflare\r\nContent-Type: text/html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (port, log) = serve_by_agent(move |a| if a == "h2" { ok("video") } else { cf503.to_string() }).await;
        let resp = send_following(&client, client.get(format!("http://127.0.0.1:{port}/seg.ts")), &p).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(*log.lock(), ["h1", "h1", "h2"]);
    }

    #[test]
    fn a_cloudflare_error_page_counts_as_a_refusal_and_a_plain_503_does_not() {
        use crate::http_dl::client::refused_by;
        use reqwest::header::{HeaderMap, HeaderValue};
        let hm = |pairs: &[(&'static str, &'static str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(*k, HeaderValue::from_static(v));
            }
            m
        };
        let cf_html = hm(&[("server", "cloudflare"), ("content-type", "text/html; charset=UTF-8")]);
        assert!(refused_by(403, &HeaderMap::new()));
        assert!(refused_by(503, &cf_html));
        // Cloudflare puts CF-Ray on every answer it passes on: the site's own overload page is not a refusal.
        assert!(!refused_by(503, &hm(&[("cf-ray", "8f00-AMS"), ("content-type", "text/html")])), "the site's own page");
        let later = hm(&[("server", "cloudflare"), ("content-type", "text/html"), ("retry-after", "30")]);
        assert!(!refused_by(503, &later), "asks to come back later");
        assert!(!refused_by(503, &hm(&[("content-type", "text/html")])), "not Cloudflare");
        assert!(!refused_by(503, &hm(&[("server", "cloudflare"), ("content-type", "video/mp2t")])), "not a page");
        for s in [200, 206, 400, 404, 410, 416, 429] {
            assert!(!refused_by(s, &cf_html), "{s}");
        }
    }
}
