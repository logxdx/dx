//! The HTTP side of extraction: one shared client, cookies from a Netscape `cookies.txt`, a proxy, and small helpers
//! that turn failures into [`ExtractError`]s.

use super::{ExtractError, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use std::time::Duration;

/// A desktop browser's User-Agent; most sites serve their normal page to it.
pub const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/138.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Default)]
pub struct HttpOptions {
    pub proxy: Option<String>,
    pub user_agent: Option<String>,
    pub cookies_file: Option<String>,
    /// `--cookies-from-browser BROWSER[+KEYRING][:PROFILE][::CONTAINER]`. With `cookies_file` too, the merged cookies
    /// are written back to that file, as yt-dlp does.
    pub cookies_from_browser: Option<String>,
    /// Extra headers sent on every request (`Name`, `value`).
    pub headers: Vec<(String, String)>,
    pub timeout_secs: Option<u64>,
    pub geo_country: Option<String>,
}

/// One cookie from a `cookies.txt` line.
#[derive(Debug, Clone, PartialEq)]
pub struct Cookie {
    pub domain: String,
    pub include_subdomains: bool,
    pub path: String,
    pub secure: bool,
    pub name: String,
    pub value: String,
    /// Unix time it expires at; None for a session cookie.
    pub expires: Option<i64>,
}

/// yt-dlp's `--sleep-requests`: milliseconds to wait before each extraction request (0 = none).
static REQUEST_PAUSE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Sets the pause before each page or API request the extractors make (`--sleep-requests SECS`).
pub fn set_request_pause(d: Duration) {
    REQUEST_PAUSE_MS.store(d.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

async fn request_pause() {
    let ms = REQUEST_PAUSE_MS.load(std::sync::atomic::Ordering::Relaxed);
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

pub struct Http {
    client: reqwest::Client,
    /// The same client without redirects followed, for reading share links hop by hop.
    no_redirect: reqwest::Client,
    pub user_agent: String,
    cookies: Vec<Cookie>,
    pub extra_headers: Vec<(String, String)>,
    /// `--proxy`, for the embedded yt-dlp extractors (which make their own requests).
    pub proxy: Option<String>,
}

impl Http {
    pub fn new(opts: &HttpOptions) -> Result<Self> {
        let build = |policy: reqwest::redirect::Policy| -> Result<reqwest::Client> {
            let mut b = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(20))
                .timeout(Duration::from_secs(opts.timeout_secs.unwrap_or(60)))
                .redirect(policy)
                .gzip(true);
            if let Some(p) = opts.proxy.as_deref().filter(|p| !p.is_empty()) {
                let proxy = reqwest::Proxy::all(p).map_err(|e| ExtractError::new("BAD_PROXY", e.to_string()))?;
                b = b.proxy(proxy);
            }
            b.build().map_err(|e| ExtractError::new("NETWORK", e.to_string()))
        };
        let client = build(reqwest::redirect::Policy::limited(10))?;
        let no_redirect = build(reqwest::redirect::Policy::none())?;
        let browser = match opts.cookies_from_browser.as_deref() {
            Some(spec) => Some(browser_cookies(spec)?),
            None => None,
        };
        let mut cookies = match opts.cookies_file.as_deref() {
            // With browser cookies, a cookies file that isn't there yet is the one to write them to.
            Some(path) if browser.is_some() && !std::path::Path::new(path).exists() => Vec::new(),
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| ExtractError::new("COOKIES", format!("can't read {path}: {e}")))?;
                parse_cookies_txt(&text)
            }
            None => Vec::new(),
        };
        if let Some(b) = browser {
            // As yt-dlp: the browser's cookies first, the file's over them, and the result saved to the file.
            cookies = crate::cookies_browser::merge(vec![b, cookies]);
            if let Some(path) = opts.cookies_file.as_deref() {
                write_private(path, &crate::cookies_browser::to_cookies_txt(&cookies))
                    .map_err(|e| ExtractError::new("COOKIES", format!("can't write {path}: {e}")))?;
            }
        }
        Ok(Http {
            client,
            no_redirect,
            user_agent: opts.user_agent.clone().unwrap_or_else(|| BROWSER_UA.to_string()),
            cookies,
            extra_headers: opts.headers.clone(),
            proxy: opts.proxy.clone().filter(|p| !p.is_empty()),
        })
    }

    /// The cookies in Netscape cookies.txt form (for the embedded yt-dlp extractors), or `None` when there are none.
    pub fn cookies_txt(&self) -> Option<String> {
        (!self.cookies.is_empty()).then(|| crate::cookies_browser::to_cookies_txt(&self.cookies))
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// The client with redirects left to the caller.
    pub fn no_redirect_client(&self) -> &reqwest::Client {
        &self.no_redirect
    }

    /// Asks for the first byte of `url` to learn what it is without downloading it: the final address, the type, the
    /// file name the host gives (`Content-Disposition`), the whole size, and the body when the answer is a page
    /// (HTML, JSON or text, up to 2 MB) rather than a file.
    pub async fn peek(&self, url: &str, headers: &[(&str, &str)]) -> Result<Peek> {
        let mut h = self.headers_for(url, headers);
        h.insert(reqwest::header::RANGE, HeaderValue::from_static("bytes=0-0"));
        h.insert(reqwest::header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        let mut r = self.send(self.client.get(url).headers(h), url).await?;
        let header = |r: &reqwest::Response, n: reqwest::header::HeaderName| {
            r.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string)
        };
        let content_type = header(&r, reqwest::header::CONTENT_TYPE).map(|s| s.to_ascii_lowercase());
        let filename = header(&r, reqwest::header::CONTENT_DISPOSITION)
            .and_then(|d| crate::http_dl::content_disposition::parse_filename(&d));
        let size = match header(&r, reqwest::header::CONTENT_RANGE) {
            Some(cr) => cr.rsplit('/').next().and_then(|t| t.trim().parse().ok()),
            None if r.status().as_u16() == 200 => r.content_length(),
            None => None,
        };
        let final_url = r.url().to_string();
        let cookies = r
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .map(|s| s.trim().to_string())
            .filter(|s| s.contains('='))
            .collect();
        let ct = content_type.as_deref().unwrap_or("");
        let is_page = filename.is_none()
            && (ct.starts_with("text/") || ct.contains("html") || ct.contains("json") || ct.contains("xml"));
        let body = if is_page {
            let mut b = Vec::new();
            while let Some(chunk) = r.chunk().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))? {
                b.extend_from_slice(&chunk);
                if b.len() >= 2 << 20 {
                    break;
                }
            }
            Some(String::from_utf8_lossy(&b).into_owned())
        } else {
            None
        };
        Ok(Peek { url: final_url, content_type, filename, size, body, cookies })
    }

    /// The `Cookie` header value for `url`, from the loaded cookies.txt.
    pub fn cookie_header(&self, url: &str) -> Option<String> {
        let u = url::Url::parse(url).ok()?;
        let host = u.host_str()?.to_ascii_lowercase();
        let path = u.path();
        let secure = u.scheme() == "https";
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        // A control character would make the whole header invalid; such a cookie is left out instead.
        let clean = |s: &str| !s.bytes().any(|b| b < 0x20 || b == 0x7f || b == b';');
        let pairs: Vec<String> = self
            .cookies
            .iter()
            .filter(|c| {
                let d = c.domain.trim_start_matches('.').to_ascii_lowercase();
                let domain_ok = host == d || ((c.include_subdomains || c.domain.starts_with('.')) && host.ends_with(&format!(".{d}")));
                domain_ok
                    && path.starts_with(&c.path)
                    && (!c.secure || secure)
                    && c.expires.is_none_or(|e| e > now)
                    && clean(&c.name)
                    && clean(&c.value)
            })
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    /// Whether any cookie applies to `url` (some sites change behaviour when signed in).
    pub fn has_cookies_for(&self, url: &str) -> bool {
        self.cookie_header(url).is_some()
    }

    fn headers_for(&self, url: &str, extra: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        let mut put = |k: &str, v: &str| {
            if let (Ok(k), Ok(v)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
                h.insert(k, v);
            }
        };
        put("User-Agent", &self.user_agent);
        put("Accept-Language", "en-US,en;q=0.9");
        for (k, v) in &self.extra_headers {
            put(k, v);
        }
        if let Some(c) = self.cookie_header(url) {
            put("Cookie", &c);
        }
        for (k, v) in extra {
            put(k, v);
        }
        h
    }

    async fn send(&self, rb: reqwest::RequestBuilder, url: &str) -> Result<reqwest::Response> {
        request_pause().await;
        let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {}", short_err(&e))))?;
        let status = r.status();
        if !status.is_success() {
            // Cloudflare's "Just a moment..." page: a JavaScript challenge dx doesn't solve.
            if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
                return Err(ExtractError::blocked(&host_of(url)));
            }
            // DataDome's bot check (Reuters, the New York Times): a 401/403 that carries its header.
            if matches!(status.as_u16(), 401 | 403) && r.headers().contains_key("x-datadome") {
                return Err(ExtractError::blocked(&host_of(url)));
            }
            let code = match status.as_u16() {
                401 | 403 => "HTTP_FORBIDDEN",
                404 | 410 => "NOT_FOUND",
                429 => "RATE_LIMITED",
                451 => "GEO_BLOCKED",
                _ => "HTTP_STATUS",
            };
            return Err(ExtractError::new(code, format!("{url} answered {status}")));
        }
        Ok(r)
    }

    /// GET a page; returns the final URL (after redirects) and the body.
    pub async fn get_text(&self, url: &str, headers: &[(&str, &str)]) -> Result<(String, String)> {
        let r = self.send(self.client.get(url).headers(self.headers_for(url, headers)), url).await?;
        let final_url = r.url().to_string();
        let body = r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        Ok((final_url, body))
    }

    /// GET a page and the `name=value` pairs its `Set-Cookie` headers gave (some sites sign media links to them).
    pub async fn get_with_cookies(&self, url: &str, headers: &[(&str, &str)]) -> Result<(String, String, Vec<String>)> {
        let r = self.send(self.client.get(url).headers(self.headers_for(url, headers)), url).await?;
        let final_url = r.url().to_string();
        let cookies = r
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .map(|s| s.trim().to_string())
            .filter(|s| s.contains('='))
            .collect();
        let body = r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        Ok((final_url, body, cookies))
    }

    /// POST with an empty body (token endpoints), answer read as JSON.
    pub async fn post_empty(&self, url: &str, headers: &[(&str, &str)]) -> Result<Value> {
        let r = self.send(self.client.post(url).headers(self.headers_for(url, headers)).body(""), url).await?;
        let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("{url}: not JSON ({e})")))
    }

    /// POST a raw body (GraphQL endpoints that want their own content type).
    pub async fn post_raw(&self, url: &str, body: String, headers: &[(&str, &str)]) -> Result<Value> {
        let r = self.send(self.client.post(url).headers(self.headers_for(url, headers)).body(body), url).await?;
        let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("{url}: not JSON ({e})")))
    }

    pub async fn get_json(&self, url: &str, headers: &[(&str, &str)]) -> Result<Value> {
        let (_, body) = self.get_text(url, headers).await?;
        serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("{url}: not JSON ({e})")))
    }

    /// GET JSON whatever the status, for APIs that explain a refusal in a JSON body. Returns (status, body).
    pub async fn get_json_status(&self, url: &str, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
        request_pause().await;
        let r = self
            .client
            .get(url)
            .headers(self.headers_for(url, headers))
            .send()
            .await
            .map_err(|e| ExtractError::new("NETWORK", format!("{url}: {}", short_err(&e))))?;
        if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
            return Err(ExtractError::blocked(&host_of(url)));
        }
        let status = r.status().as_u16();
        let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        match serde_json::from_str(&text) {
            Ok(v) => Ok((status, v)),
            Err(_) if status >= 400 => Err(ExtractError::new("HTTP_STATUS", format!("{url} answered {status}"))),
            Err(e) => Err(ExtractError::parse(format!("{url}: not JSON ({e})"))),
        }
    }

    /// POST JSON; the answer as JSON and the `name=value` pairs its `Set-Cookie` headers gave.
    pub async fn post_json_cookies(&self, url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<(Value, Vec<String>)> {
        let mut h = self.headers_for(url, headers);
        h.insert(reqwest::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let r = self.send(self.client.post(url).headers(h).body(body.to_string()), url).await?;
        let cookies = r
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .map(|s| s.trim().to_string())
            .filter(|s| s.contains('='))
            .collect();
        let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        let v = serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("{url}: not JSON ({e})")))?;
        Ok((v, cookies))
    }

    pub async fn post_json(&self, url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<Value> {
        let mut h = self.headers_for(url, headers);
        h.insert(reqwest::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let r = self.send(self.client.post(url).headers(h).body(body.to_string()), url).await?;
        let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("{url}: not JSON ({e})")))
    }

    pub async fn post_form(&self, url: &str, form: &[(&str, &str)], headers: &[(&str, &str)]) -> Result<String> {
        let mut h = self.headers_for(url, headers);
        h.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
        let r = self.send(self.client.post(url).headers(h).body(body), url).await?;
        r.text().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))
    }

    /// POST a form; the final URL (after redirects) and the raw body, for answers not in UTF-8.
    pub async fn post_form_bytes(&self, url: &str, form: &[(&str, &str)], headers: &[(&str, &str)]) -> Result<(String, Vec<u8>)> {
        let mut h = self.headers_for(url, headers);
        h.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
        let r = self.send(self.client.post(url).headers(h).body(body), url).await?;
        let final_url = r.url().to_string();
        let bytes = r.bytes().await.map_err(|e| ExtractError::new("NETWORK", short_err(&e)))?;
        Ok((final_url, bytes.to_vec()))
    }

    /// The final URL and Content-Type of `url`, without reading the body (a HEAD, or a GET cut short).
    pub async fn probe(&self, url: &str, headers: &[(&str, &str)]) -> Result<(String, Option<String>, Option<u64>)> {
        let r = self.send(self.client.get(url).headers(self.headers_for(url, headers)), url).await?;
        let ct = r
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_ascii_lowercase());
        Ok((r.url().to_string(), ct, r.content_length()))
    }
}

/// What [`Http::peek`] learned about a link.
#[derive(Debug, Clone, Default)]
pub struct Peek {
    /// The address after redirects.
    pub url: String,
    pub content_type: Option<String>,
    /// From `Content-Disposition`, not sanitised.
    pub filename: Option<String>,
    /// The whole file's size.
    pub size: Option<u64>,
    /// The page, when the answer was one instead of a file.
    pub body: Option<String>,
    /// `name=value` pairs from `Set-Cookie`.
    pub cookies: Vec<String>,
}

fn host_of(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| url.to_string())
}

fn short_err(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(inner) = src {
        s = format!("{s}: {inner}");
        src = inner.source();
    }
    s.chars().take(300).collect()
}

/// Parses a Netscape/Mozilla `cookies.txt` (the format browser extensions and yt-dlp export).
pub fn parse_cookies_txt(text: &str) -> Vec<Cookie> {
    text.lines()
        .filter_map(|line| {
            let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
            if line.starts_with('#') || line.trim().is_empty() {
                return None;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 7 {
                return None;
            }
            Some(Cookie {
                domain: f[0].to_string(),
                include_subdomains: f[1].eq_ignore_ascii_case("TRUE"),
                path: f[2].to_string(),
                secure: f[3].eq_ignore_ascii_case("TRUE"),
                name: f[5].to_string(),
                value: f[6].trim_end_matches('\r').to_string(),
                // 0 or empty: a session cookie.
                expires: f[4].trim().parse::<f64>().ok().map(|e| e as i64).filter(|&e| e > 0),
            })
        })
        .collect()
}

/// The cookies `--cookies-from-browser SPEC` names, read once per process (later clients reuse them, so a keyring
/// is asked once). Prints one line to stderr with the count and the database read; never a value.
fn browser_cookies(spec: &str) -> Result<Vec<Cookie>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, std::result::Result<Vec<Cookie>, String>>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let r = cache.entry(spec.to_string()).or_insert_with(|| {
        let parsed = crate::cookies_browser::BrowserSpec::parse(spec)?;
        let loaded = crate::cookies_browser::load(&parsed)?;
        eprintln!("dx: {}", loaded.summary(&parsed));
        Ok(loaded.cookies)
    });
    r.clone().map_err(|e| ExtractError::new("COOKIES", e))
}

/// Writes a file only its owner can read (it holds login cookies).
fn write_private(path: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cookies_txt_and_matches_domains() {
        let txt = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n#HttpOnly_www.x.com\tFALSE\t/\tFALSE\t0\tauth\t1\n";
        let c = parse_cookies_txt(txt);
        assert_eq!(c.len(), 2);
        let http = Http { client: reqwest::Client::new(), no_redirect: reqwest::Client::new(), user_agent: String::new(), cookies: c, extra_headers: vec![], proxy: None };
        assert_eq!(http.cookie_header("https://www.youtube.com/watch").as_deref(), Some("SID=abc"));
        assert_eq!(http.cookie_header("http://www.youtube.com/watch"), None, "secure cookie over http");
        assert_eq!(http.cookie_header("https://www.x.com/a").as_deref(), Some("auth=1"));
        assert_eq!(http.cookie_header("https://api.x.com/a"), None, "host-only cookie");
    }

    #[test]
    fn skips_expired_and_unsendable_cookies() {
        let txt = "a.com\tFALSE\t/\tFALSE\t1000\told\t1\na.com\tFALSE\t/\tFALSE\t0\tsession\t2\n\
                   a.com\tFALSE\t/\tFALSE\t4102444800\tlater\t3\na.com\tFALSE\t/\tFALSE\t0\tbad\tx\u{1}y\n";
        let c = parse_cookies_txt(txt);
        assert_eq!(c[0].expires, Some(1000));
        assert_eq!(c[1].expires, None);
        let http = Http { client: reqwest::Client::new(), no_redirect: reqwest::Client::new(), user_agent: String::new(), cookies: c, extra_headers: vec![], proxy: None };
        assert_eq!(http.cookie_header("https://a.com/").as_deref(), Some("session=2; later=3"));
    }

    #[test]
    fn browser_cookies_merge_into_the_cookies_file() {
        let dir = std::env::temp_dir().join(format!("dx-http-cookies-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cookies.txt");
        std::fs::write(&file, "# Netscape HTTP Cookie File\n.example.com\tTRUE\t/\tFALSE\t0\tnone\tfrom-file\n").unwrap();
        let profile = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/cookies/firefox");
        let http = Http::new(&HttpOptions {
            cookies_file: Some(file.to_string_lossy().into_owned()),
            cookies_from_browser: Some(format!("firefox:{profile}")),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(http.cookies.len(), 4);
        // The fixture's cookies expired in 2025; the file's session cookie replaced the browser's `none`.
        assert_eq!(http.cookie_header("https://www.example.com/").as_deref(), Some("none=from-file"));
        let written = parse_cookies_txt(&std::fs::read_to_string(&file).unwrap());
        assert_eq!(written, http.cookies);
        // A cookies file that doesn't exist yet is created, readable by its owner only.
        let new = dir.join("new.txt");
        Http::new(&HttpOptions {
            cookies_file: Some(new.to_string_lossy().into_owned()),
            cookies_from_browser: Some(format!("firefox:{profile}::Work stuff")),
            ..Default::default()
        })
        .unwrap();
        let written = parse_cookies_txt(&std::fs::read_to_string(&new).unwrap());
        assert_eq!(written.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["work"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&new).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
