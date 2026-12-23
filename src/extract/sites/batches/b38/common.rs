//! Helpers shared by the batch-38 sites: requests that keep the status of a refusal (bot checks answered BLOCKED),
//! HTML cleanup, hidden form inputs, an element's inner HTML by class, ISO-8859-2 pages and an id for API calls.

use crate::extract::util::{host, html_unescape};
use crate::extract::{ExtractError, Http, Result};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// Whether `body` is a bot check (Cloudflare, Akamai's "Access Denied") rather than the page asked for.
/// (A served page may load Cloudflare's Turnstile script for a form, so that script alone is not a bot check.)
pub fn is_challenge(body: &str) -> bool {
    let head: String = body.chars().take(6000).collect::<String>().to_ascii_lowercase();
    head.contains("<title>just a moment...</title>")
        || head.contains("<title>access denied</title>")
        || head.contains("cf-chl-")
        || head.contains("captcha-delivery.com")
}

/// Whether a refused request's body is a bot check.
fn refused_by_challenge(body: &str) -> bool {
    is_challenge(body) || body.chars().take(6000).collect::<String>().contains("challenges.cloudflare.com")
}

fn request(http: &Http, rb: reqwest::RequestBuilder, url: &str, headers: &[(&str, &str)]) -> reqwest::RequestBuilder {
    let mut rb = rb;
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        rb = rb.header("User-Agent", &http.user_agent);
    }
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")) {
        if let Some(c) = http.cookie_header(url) {
            rb = rb.header("Cookie", c);
        }
    }
    for (k, v) in &http.extra_headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    rb
}

async fn finish(r: reqwest::Response, url: &str) -> Result<(u16, String, Vec<u8>)> {
    if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
        return Err(ExtractError::blocked(&host(url)));
    }
    let status = r.status().as_u16();
    let final_url = r.url().to_string();
    let body = r.bytes().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?.to_vec();
    if status >= 400 && refused_by_challenge(&String::from_utf8_lossy(&body)) {
        return Err(ExtractError::blocked(&host(url)));
    }
    Ok((status, final_url, body))
}

/// GET `url` whatever the status: (status, final URL, raw body). Sends the `--cookies` that apply and
/// `--add-header`s; a Cloudflare challenge is answered BLOCKED.
pub async fn get_raw(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String, Vec<u8>)> {
    let rb = request(http, http.client().get(url), url, headers);
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    finish(r, url).await
}

/// GET `url` whatever the status: (status, final URL, body as text).
pub async fn get_status(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    let (s, u, b) = get_raw(http, url, headers).await?;
    Ok((s, u, String::from_utf8_lossy(&b).into_owned()))
}

/// POST `body` (with its content type) whatever the status: (status, body as text).
pub async fn post_status(http: &Http, url: &str, body: String, content_type: &str, headers: &[(&str, &str)]) -> Result<(u16, String)> {
    let rb = request(http, http.client().post(url).header("Content-Type", content_type).body(body), url, headers);
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    let (s, _, b) = finish(r, url).await?;
    Ok((s, String::from_utf8_lossy(&b).into_owned()))
}

/// The error for a refused request of `site`.
pub fn status_error(site: &str, what: &str, status: u16) -> ExtractError {
    match status {
        404 | 410 => ExtractError::unavailable(format!("{site}: {what} not found")),
        401 => ExtractError::login(format!("{site}: {what} needs a signed-in account")),
        403 => ExtractError::new("HTTP_FORBIDDEN", format!("{site}: {what} answered 403")),
        451 => ExtractError::new("GEO_BLOCKED", format!("{site}: {what} is not available from your country")),
        s => ExtractError::new("HTTP_STATUS", format!("{site}: {what} answered {s}")),
    }
}

/// A page of `site`: (final URL, body). 404/410 is "not found", a bot check BLOCKED.
pub async fn page(http: &Http, url: &str, site: &str) -> Result<(String, String)> {
    let (status, final_url, body) = get_status(http, url, &[]).await?;
    match status {
        200..=299 if is_challenge(&body) => Err(ExtractError::blocked(site)),
        200..=299 => Ok((final_url, body)),
        s => Err(status_error(site, "the page", s)),
    }
}

/// JSON from `url` of `site`, refusals turned into their error.
pub async fn json(http: &Http, url: &str, site: &str, headers: &[(&str, &str)]) -> Result<serde_json::Value> {
    let (status, _, body) = get_status(http, url, headers).await?;
    if !(200..300).contains(&status) {
        return Err(status_error(site, "the API", status));
    }
    serde_json::from_str(&body).map_err(|_| {
        if is_challenge(&body) {
            ExtractError::blocked(site)
        } else {
            ExtractError::parse(format!("{site}: the API did not answer JSON"))
        }
    })
}

/// yt-dlp's `clean_html`: line breaks for `<br>` and paragraph ends, tags dropped, entities decoded, spaces trimmed.
pub fn clean_html(s: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    static P: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    static SP: OnceLock<Regex> = OnceLock::new();
    let s = s.replace('\n', " ");
    let s = re(&SP, r"\s+").replace_all(&s, " ");
    let s = re(&BR, r"(?i)\s*<\s*br\s*/?\s*>\s*").replace_all(&s, "\n");
    let s = re(&P, r"(?i)\s*</p>\s*<p[^>]*>\s*").replace_all(&s, "\n");
    let s = re(&TAG, r"<[^>]*>").replace_all(&s, "");
    html_unescape(&s).trim().to_string()
}

/// The `<input type="hidden">` fields of a page, by name (or id).
pub fn hidden_inputs(html: &str) -> BTreeMap<String, String> {
    static INPUT: OnceLock<Regex> = OnceLock::new();
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let mut out = BTreeMap::new();
    for m in re(&INPUT, r"(?is)<input\b[^>]*>").find_iter(html) {
        let mut attrs = BTreeMap::new();
        for c in re(&ATTR, r#"(?s)([\w-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).captures_iter(m.as_str()) {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|x| x.as_str()).unwrap_or("");
            attrs.insert(c[1].to_ascii_lowercase(), html_unescape(v));
        }
        if !attrs.get("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("submit")) {
            continue;
        }
        if let Some(name) = attrs.get("name").or(attrs.get("id")) {
            out.insert(name.clone(), attrs.get("value").cloned().unwrap_or_default());
        }
    }
    out
}

/// The inner HTML of the first element whose `class` list holds `class` (yt-dlp's `get_element_by_class`).
pub fn element_by_class(html: &str, class: &str) -> Option<String> {
    let pat = format!(r#"(?is)<([a-zA-Z][\w-]*)\b[^>]*\bclass\s*=\s*["'](?:[^"']*\s)?{}(?:\s[^"']*)?["'][^>]*>"#, regex::escape(class));
    let open = Regex::new(&pat).ok()?.captures(html)?;
    let tag = open[1].to_ascii_lowercase();
    let start = open.get(0)?.end();
    // Find the matching close tag, counting nested elements of the same name.
    let tags = Regex::new(&format!(r"(?i)<(/?){tag}\b[^>]*>")).ok()?;
    let mut depth = 1;
    for t in tags.captures_iter(&html[start..]) {
        if t[1].is_empty() {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return Some(html[start..start + t.get(0)?.start()].to_string());
            }
        }
    }
    None
}

/// ISO-8859-2 (Latin-2, Central European) bytes as a string.
pub fn latin2(bytes: &[u8]) -> String {
    const HIGH: [u16; 96] = [
        0x00A0, 0x0104, 0x02D8, 0x0141, 0x00A4, 0x013D, 0x015A, 0x00A7, 0x00A8, 0x0160, 0x015E, 0x0164, 0x0179, 0x00AD, 0x017D, 0x017B,
        0x00B0, 0x0105, 0x02DB, 0x0142, 0x00B4, 0x013E, 0x015B, 0x02C7, 0x00B8, 0x0161, 0x015F, 0x0165, 0x017A, 0x02DD, 0x017E, 0x017C,
        0x0154, 0x00C1, 0x00C2, 0x0102, 0x00C4, 0x0139, 0x0106, 0x00C7, 0x010C, 0x00C9, 0x0118, 0x00CB, 0x011A, 0x00CD, 0x00CE, 0x010E,
        0x0110, 0x0143, 0x0147, 0x00D3, 0x00D4, 0x0150, 0x00D6, 0x00D7, 0x0158, 0x016E, 0x00DA, 0x0170, 0x00DC, 0x00DD, 0x0162, 0x00DF,
        0x0155, 0x00E1, 0x00E2, 0x0103, 0x00E4, 0x013A, 0x0107, 0x00E7, 0x010D, 0x00E9, 0x0119, 0x00EB, 0x011B, 0x00ED, 0x00EE, 0x010F,
        0x0111, 0x0144, 0x0148, 0x00F3, 0x00F4, 0x0151, 0x00F6, 0x00F7, 0x0159, 0x016F, 0x00FA, 0x0171, 0x00FC, 0x00FD, 0x0163, 0x02D9,
    ];
    bytes
        .iter()
        .map(|&b| if b < 0xA0 { b as char } else { char::from_u32(HIGH[(b - 0xA0) as usize] as u32).unwrap_or('?') })
        .collect()
}

/// A random-looking UUID (v4 layout) for APIs that want a device or client id.
pub fn uuid4() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_usize(i);
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Seconds since the epoch.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// A count as sites print it: `1,234`, `1.2K`, `3M`.
pub fn parse_count(s: &str) -> Option<u64> {
    let t = s.trim().replace(',', "");
    if t.is_empty() {
        return None;
    }
    let (num, mul) = match t.chars().last()?.to_ascii_uppercase() {
        'K' => (&t[..t.len() - 1], 1e3),
        'M' => (&t[..t.len() - 1], 1e6),
        'B' => (&t[..t.len() - 1], 1e9),
        _ => (&t[..], 1.0),
    };
    num.trim().parse::<f64>().ok().map(|n| (n * mul).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(clean_html("<p>a &amp; b<br/>c</p>\n<p>d</p>"), "a & b\nc\nd");
        let h = hidden_inputs(r#"<input type="hidden" name="HiddenmyhHlsLink" value="https://x/a.m3u8?x=1&amp;y=2"><input type=text name=q value=z><input name="HiddenThumbnail" type="hidden" id="t" value="t.jpg" />"#);
        assert_eq!(h.get("HiddenmyhHlsLink").map(String::as_str), Some("https://x/a.m3u8?x=1&y=2"));
        assert_eq!(h.get("HiddenThumbnail").map(String::as_str), Some("t.jpg"));
        assert!(!h.contains_key("q"));
        let html = r#"<div class="x video_title y"><span>Cat <b>blep</b></span></div><div class="descr_long">d</div>"#;
        assert_eq!(element_by_class(html, "video_title").as_deref(), Some("<span>Cat <b>blep</b></span>"));
        assert_eq!(element_by_class(html, "descr_long").as_deref(), Some("d"));
        assert_eq!(element_by_class(html, "nope"), None);
        assert_eq!(latin2(b"Cserk\xe9szek n\xe9pszer\xfb \xf5"), "Cserkészek népszerű ő");
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(!is_challenge(r#"<title>Figma | German UPA</title><script src="https://challenges.cloudflare.com/turnstile/v0/api.js"></script>"#));
        assert!(is_challenge("<html><head><title>Just a moment...</title>"));
        assert!(refused_by_challenge(r#"<script src="https://challenges.cloudflare.com/x"></script>"#));
        assert_eq!(parse_count("1,234"), Some(1234));
        assert_eq!(parse_count("1.5K"), Some(1500));
        assert_eq!(parse_count(""), None);
    }
}
