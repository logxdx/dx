//! Helpers shared by this batch's sites: fetching a page with bot checks reported as such, tag attributes, JavaScript
//! object literals read as JSON, JW Player media through dx's JW extractor, Brightcove player links, and picking one
//! item of a page that holds several (`#dx-item=<id>` in the link).

use crate::extract::sites::jwplayer;
use crate::extract::util::{enc, html_unescape};
use crate::extract::{ExtractError, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// dx's own User-Agent, for sites that challenge a browser User-Agent sent by a non-browser client.
pub const DX_UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

/// Whether `body` is a bot check or challenge page rather than the page asked for.
pub fn is_challenge(body: &str) -> bool {
    let head: String = body.chars().take(6000).collect();
    let b = head.to_ascii_lowercase();
    body.trim().is_empty()
        || b.contains("<title>client challenge</title>")
        || b.contains("captcha-delivery.com")
        || b.contains("verifying your device")
        || b.contains("<title>just a moment...</title>")
        || b.contains("identifié comme automatisé")
        || b.contains("<title>access denied</title>")
}

/// GET `url` as a page of `site`: a refusal (403, Akamai's "Access Denied", 402) or a challenge page is a bot check.
pub async fn page(http: &Http, url: &str, site: &str, headers: &[(&str, &str)]) -> Result<(String, String)> {
    match http.get_text(url, headers).await {
        Ok((final_url, body)) if is_challenge(&body) => {
            let _ = final_url;
            Err(ExtractError::blocked(site))
        }
        Ok(x) => Ok(x),
        Err(e) if e.code == "HTTP_FORBIDDEN" || (e.code == "HTTP_STATUS" && e.message.contains(" 402 ")) => Err(ExtractError::blocked(site)),
        Err(e) => Err(e),
    }
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// The attributes of one HTML start tag, names lowercased and values HTML-decoded.
pub fn attrs(tag: &str) -> BTreeMap<String, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r#"(?s)([A-Za-z_:][-A-Za-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
        .captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|m| m.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), html_unescape(v))
        })
        .collect()
}

/// The index just past the bracket that closes the one at `start` (strings in either quote skipped).
fn balanced_end(b: &[u8], start: usize) -> Option<usize> {
    let (mut depth, mut in_str, mut quote, mut i) = (0i32, false, b'"', start);
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == quote {
                in_str = false;
            }
        } else {
            match c {
                b'"' | b'\'' => {
                    in_str = true;
                    quote = c;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// JavaScript's bare `undefined` (outside strings) as JSON's `null`.
pub fn undefined_to_null(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let (mut i, mut last, mut in_str) = (0usize, 0usize, false);
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
        } else if b[i..].starts_with(b"undefined") && (i == 0 || !ident(b[i - 1])) && b.get(i + 9).is_none_or(|&n| !ident(n)) {
            out.push_str(&s[last..i]);
            out.push_str("null");
            i += 9;
            last = i;
            continue;
        }
        i += 1;
    }
    out.push_str(&s[last.min(s.len())..]);
    out
}

/// The JSON-like object or array that starts after the first match of `marker` in `text`, with `undefined` read as
/// `null`.
pub fn js_json_after(text: &str, marker: &Regex) -> Option<Value> {
    js_json_at(text, marker.find(text)?.end())
}

/// The JSON-like object or array that starts at `from` (after blanks), with `undefined` read as `null`.
pub fn js_json_at(text: &str, from: usize) -> Option<Value> {
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if !matches!(b.get(i), Some(b'{' | b'[')) {
        return None;
    }
    let end = balanced_end(b, i)?;
    serde_json::from_str(&undefined_to_null(&text[i..end])).ok()
}

/// Next.js's `__NEXT_DATA__` blob.
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(&RE, r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#).captures(html)?;
    serde_json::from_str(c[1].trim()).ok()
}

/// The JW Player link dx's JW extractor takes for media `id`.
pub fn jw_url(id: &str) -> String {
    format!("https://cdn.jwplayer.com/v2/media/{id}")
}

/// JW Player media `id` as a video (from JW's public feed), attributed to `extractor` and `page`.
pub async fn jw_media(http: &Http, id: &str, extractor: &str, page: &str) -> Result<Media> {
    let feed = http.get_json(&jw_url(id), &[]).await?;
    let item = feed["playlist"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("JW Player: media not found"))?;
    jwplayer::media_from_item(item, extractor, page)
}

/// A Brightcove web player link (`players.brightcove.net/<account>/<player>_default/index.html?videoId=<id>`).
pub fn brightcove_url(account: &str, player: &str, video: &str) -> String {
    format!("https://players.brightcove.net/{account}/{player}_default/index.html?videoId={}", enc(video))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_and_js_objects() {
        let a = attrs(r#"<div class="x" data-video-id="123" data-title="L&#39;Islam &quot;x&quot;" playerid='abc' hidden>"#);
        assert_eq!(a["data-video-id"], "123");
        assert_eq!(a["data-title"], "L'Islam \"x\"");
        assert_eq!(a["playerid"], "abc");
        assert_eq!(undefined_to_null(r#"{"a":undefined,"b":"undefined","c":[undefined],"undefinedX":1}"#), r#"{"a":null,"b":"undefined","c":[null],"undefinedX":1}"#);
        let m = Regex::new(r"window\.App\s*=").unwrap();
        let v = js_json_after(r#"<script>window.App={"x":{"y":undefined,"s":"a}b"}};</script>"#, &m).unwrap();
        assert!(v["x"]["y"].is_null());
        assert_eq!(v["x"]["s"], "a}b");
    }

    #[test]
    fn challenges_and_items() {
        assert!(is_challenge("<html><head><title>Client Challenge</title></head></html>"));
        assert!(is_challenge(""));
        assert!(is_challenge("<script src=\"https://ct.captcha-delivery.com/i.js\"></script>"));
        assert!(!is_challenge("<html><title>News</title></html>"));
        let l = item_link("https://www.bfmtv.com/x_AV-202101060198.html#f", "6196747868001");
        assert_eq!(split_item(&l), ("https://www.bfmtv.com/x_AV-202101060198.html".into(), Some("6196747868001".into())));
        assert_eq!(brightcove_url("1", "default", "ref:a b"), "https://players.brightcove.net/1/default_default/index.html?videoId=ref%3Aa+b");
    }
}
