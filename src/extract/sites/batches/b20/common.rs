//! Helpers shared by the batch-20 sites: pages fetched with bot checks reported as such, requests that keep the
//! status of a refusal, tag attributes, Next.js data, JW Player media through dx's JW extractor, and picking one item
//! of a page that lists several (`#dx-item=<id>` in the link).

use crate::extract::sites::jwplayer;
use crate::extract::util::{enc, host, html_unescape};
use crate::extract::{ExtractError, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// Whether `body` is a bot check (Cloudflare, Akamai's "Access Denied") rather than the page asked for.
pub fn is_challenge(body: &str) -> bool {
    let head: String = body.chars().take(6000).collect::<String>().to_ascii_lowercase();
    head.contains("<title>just a moment...</title>")
        || head.contains("<title>access denied</title>")
        || head.contains("challenges.cloudflare.com")
        || head.contains("captcha-delivery.com")
}

/// GET `url` whatever the status: (status, final URL, body). Sends the `--cookies` that apply and `--add-header`s; a
/// Cloudflare challenge or Akamai refusal is answered BLOCKED.
pub async fn get_status(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    let mut rb = http.client().get(url);
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        rb = rb.header("User-Agent", &http.user_agent);
    }
    if let Some(c) = http.cookie_header(url) {
        rb = rb.header("Cookie", c);
    }
    for (k, v) in &http.extra_headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
        return Err(ExtractError::blocked(&host(url)));
    }
    let status = r.status().as_u16();
    let final_url = r.url().to_string();
    let body = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    if status >= 400 && is_challenge(&body) {
        return Err(ExtractError::blocked(&host(url)));
    }
    Ok((status, final_url, body))
}

/// GET `url`'s raw bytes (for answers in a legacy charset).
pub async fn get_bytes(http: &Http, url: &str) -> Result<Vec<u8>> {
    let mut rb = http.client().get(url).header("User-Agent", &http.user_agent);
    if let Some(c) = http.cookie_header(url) {
        rb = rb.header("Cookie", c);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    let status = r.status().as_u16();
    if status == 404 || status == 410 {
        return Err(ExtractError::new("NOT_FOUND", format!("{url} answered {status}")));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("{url} answered {status}")));
    }
    Ok(r.bytes().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?.to_vec())
}

/// A page of `site`: (final URL, body). 404/410 is "not found", a bot check BLOCKED.
pub async fn page(http: &Http, url: &str, site: &str) -> Result<(String, String)> {
    let (status, final_url, body) = get_status(http, url, &[]).await?;
    match status {
        200..=299 if is_challenge(&body) => Err(ExtractError::blocked(site)),
        200..=299 => Ok((final_url, body)),
        404 | 410 => Err(ExtractError::unavailable(format!("{site}: page not found"))),
        403 => Err(ExtractError::blocked(site)),
        s => Err(ExtractError::new("HTTP_STATUS", format!("{site}: {url} answered {s}"))),
    }
}

/// Latin-1 bytes as text.
pub fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// The attributes of one HTML start tag, names lowercased and values HTML-decoded.
pub fn attrs(tag: &str) -> BTreeMap<String, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r#"(?s)([A-Za-z_:@][-A-Za-z0-9_:.@]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
        .captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), html_unescape(v))
        })
        .collect()
}

/// Next.js's `__NEXT_DATA__` blob.
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(&RE, r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#).captures(html)?;
    serde_json::from_str(c[1].trim()).ok()
}

/// HTML with its tags removed, entities decoded and blank runs collapsed.
pub fn clean_html(s: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    static BR: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p>\s*<p[^>]*>").replace_all(s, "\n");
    let s = re(&TAG, r"(?s)<[^>]+>").replace_all(&s, "");
    html_unescape(&s)
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// JW Player media `id` as a video (from JW's public feed), attributed to `extractor` and `page`.
pub async fn jw_media(http: &Http, id: &str, extractor: &str, page: &str) -> Result<Media> {
    let feed = http.get_json(&format!("https://cdn.jwplayer.com/v2/media/{id}"), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable(format!("{extractor}: video not found"))
        } else {
            e
        }
    })?;
    let item = feed["playlist"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("JW Player: media not found"))?;
    jwplayer::media_from_item(item, extractor, page)
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), enc(id))
}

/// The page without an item id, and the item id when there is one.
pub fn split_item(url: &str) -> (String, Option<String>) {
    match url.split_once(ITEM) {
        Some((base, id)) => {
            let id = url::form_urlencoded::parse(format!("i={id}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (base.to_string(), id.filter(|i| !i.is_empty()))
        }
        None => (url.split('#').next().unwrap_or(url).to_string(), None),
    }
}

/// The payload of a JWT (not verified), as JSON.
pub fn jwt_payload(token: &str) -> Option<Value> {
    let part = token.split('.').nth(1)?;
    serde_json::from_slice(&crate::extract::util::base64_decode(part)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let a = attrs(r#"<button alt="Anhören" data-audio-diraid="d9cc1856" data-x='a &amp; b' :sources="[1]">"#);
        assert_eq!(a["data-audio-diraid"], "d9cc1856");
        assert_eq!(a["data-x"], "a & b");
        assert_eq!(a[":sources"], "[1]");
        assert_eq!(split_item(&item_link("https://x.de/a.html#y", "ab c")), ("https://x.de/a.html".into(), Some("ab c".into())));
        assert_eq!(split_item("https://x.de/a.html"), ("https://x.de/a.html".into(), None));
        assert!(is_challenge("<html><head><title>Just a moment...</title>"));
        assert!(!is_challenge("<html><head><title>News</title>"));
        assert_eq!(clean_html("<p>a  <b>b</b></p><p>c &amp; d</p>"), "a b\nc & d");
        assert_eq!(latin1(&[0x4d, 0xfc]), "Mü");
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJleHAiOjEsImFjY2Vzc01ldGhvZHMiOlsiZnJlZSJdfQ.sig";
        assert_eq!(jwt_payload(jwt).unwrap()["exp"], 1);
    }
}
