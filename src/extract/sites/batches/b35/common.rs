//! Helpers the batch-35 sites share: regex cells, HTML cleaning and attributes (copied from batch 29), requests that
//! read the answer whatever its status, JavaScript objects read as JSON, Next.js page data, JW Player setups handed
//! to dx's JW Player reader, and an `#dx-item=` link for playlist entries that have no page of their own.
#![allow(dead_code)]

use super::js::{close_of, js_to_json};
use crate::extract::util::{html_unescape, jstr, url_join};
use crate::extract::{ExtractError, Format, Http, Media, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

pub fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// HTML as plain text: `<br>` and `</p>` become line breaks, tags go, entities are decoded, blank lines dropped.
pub fn clean_html(s: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p>").replace_all(s, "\n");
    let t = html_unescape(&re(&TAG, r"<[^>]+>").replace_all(&s, ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The inner HTML of the element whose `id` is `id` (nested elements of the same tag counted).
pub fn element_by_id(html: &str, id: &str) -> Option<String> {
    let open = Regex::new(&format!(r#"(?i)<([a-z0-9]+)\s[^>]*\bid\s*=\s*["']{}["'][^>]*>"#, regex::escape(id))).ok()?;
    let m = open.captures(html)?;
    let tag = m.get(1)?.as_str().to_ascii_lowercase();
    let start = m.get(0)?.end();
    let any = Regex::new(&format!(r"(?i)<(/?){tag}\b[^>]*>")).ok()?;
    let mut depth = 1;
    for t in any.captures_iter(&html[start..]) {
        if &t[1] == "/" {
            depth -= 1;
            if depth == 0 {
                return Some(html[start..start + t.get(0)?.start()].to_string());
            }
        } else if !t[0].ends_with("/>") {
            depth += 1;
        }
    }
    Some(html[start..].to_string())
}

/// The first capture group 1 of the first pattern of `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| Regex::new(p).ok()?.captures(text)?.get(1).map(|m| m.as_str().to_string()))
}

/// Sends `rb` (dx's User-Agent and the `--cookies` that apply added; `headers` replace dx's own of the same name)
/// and reads the answer whatever its status: (status, final URL, body). A Cloudflare challenge answers BLOCKED.
pub async fn send_text(http: &Http, url: &str, mut rb: reqwest::RequestBuilder, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    let has = |name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    if !has("user-agent") {
        rb = rb.header("User-Agent", &http.user_agent);
    }
    if !has("accept-language") {
        rb = rb.header("Accept-Language", "en-US,en;q=0.9");
    }
    if let Some(c) = http.cookie_header(url).filter(|_| !has("cookie")) {
        rb = rb.header("Cookie", c);
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
        return Err(ExtractError::blocked(&crate::extract::util::host(url)));
    }
    let status = r.status().as_u16();
    let final_url = r.url().to_string();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    Ok((status, final_url, text))
}

/// GET a page whatever its status: (status, final URL, body).
pub async fn get_text_status(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    send_text(http, url, http.client().get(url), headers).await
}

/// GET whatever the answer's status: (status, JSON answer or `Null`).
pub async fn get_json_status(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    let (s, _, t) = get_text_status(http, url, headers).await?;
    Ok((s, serde_json::from_str(&t).unwrap_or(Value::Null)))
}

/// POST a form whatever the answer's status: (status, body).
pub async fn post_form_status(http: &Http, url: &str, form: &[(&str, &str)], headers: &[(&str, &str)]) -> Result<(u16, String)> {
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form.iter()).finish();
    let mut rb = http.client().post(url).body(body);
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        rb = rb.header("Content-Type", "application/x-www-form-urlencoded");
    }
    let (s, _, t) = send_text(http, url, rb, headers).await?;
    Ok((s, t))
}

/// POST `body` as JSON whatever the answer's status: (status, JSON answer or `Null`).
pub async fn post_status_json(http: &Http, url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    let mut rb = http.client().post(url).body(body.to_string());
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        rb = rb.header("Content-Type", "application/json");
    }
    let (s, _, t) = send_text(http, url, rb, headers).await?;
    Ok((s, serde_json::from_str(&t).unwrap_or(Value::Null)))
}

/// The JavaScript object or array literal that starts at the first `{`/`[` at or after `from` (only blanks, `=`,
/// `:` or `(` before it), read as JSON.
pub fn js_object_at(text: &str, from: usize) -> Option<Value> {
    let rest = &text[from..];
    let skip = rest.find(|c: char| !(c.is_whitespace() || c == '=' || c == ':' || c == '('))?;
    if !rest[skip..].starts_with(['{', '[']) {
        return None;
    }
    let c: Vec<char> = rest[skip..].chars().collect();
    let end = close_of(&c, 0)?;
    let lit: String = c[..end].iter().collect();
    serde_json::from_str(&lit).ok().or_else(|| serde_json::from_str(&js_to_json(&lit)).ok())
}

/// The JavaScript object right after the first match of `marker`, read as JSON.
pub fn js_object_after(text: &str, marker: &str) -> Option<Value> {
    let m = Regex::new(marker).ok()?.find(text)?;
    js_object_at(text, m.end())
}

/// The JSON a Next.js page embeds (`<script id="__NEXT_DATA__">`).
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let c = re(&RE, r#"(?s)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.+?)</script>"#).captures(html)?;
    serde_json::from_str(&c[1]).ok()
}

/// A JW Player setup (yt-dlp's `_parse_jwplayer_data`) as a video through dx's JW Player reader: the first item of
/// its `playlist`, or the setup itself, with a single `file` turned into a source and links resolved against `base`.
pub fn jw_media(data: &Value, id: &str, extractor: &str, webpage_url: &str, base: &str) -> Result<Media> {
    let mut item = match data["playlist"].as_array().and_then(|a| a.first()) {
        Some(i) => i.clone(),
        None => data.clone(),
    };
    if item.get("sources").and_then(Value::as_array).is_none_or(|a| a.is_empty()) {
        if let Some(f) = jstr(&item, &["file"]) {
            item["sources"] = json!([{"file": f, "type": item["type"].clone()}]);
        }
    }
    if let Some(srcs) = item["sources"].as_array_mut() {
        for s in srcs {
            if let Some(f) = jstr(s, &["file"]) {
                s["file"] = json!(url_join(base, &f));
            }
            // vid.ly and other old setups name the type (`hls`, `mp4`) instead of a MIME type.
            match jstr(s, &["type"]).as_deref() {
                Some("hls") => s["type"] = json!("application/vnd.apple.mpegurl"),
                Some("dash") => s["type"] = json!("application/dash+xml"),
                Some(t) if !t.contains('/') => s["type"] = json!(format!("video/{t}")),
                _ => {}
            }
        }
    }
    if jstr(&item, &["mediaid"]).is_none() {
        item["mediaid"] = json!(id);
    }
    crate::extract::sites::jwplayer::media_from_item(&item, extractor, webpage_url)
}

/// An HLS playlist as a format that holds only audio.
pub fn hls_audio(id: &str, url: &str, acodec: &str) -> Format {
    let mut f = Format::hls(id, url).audio_only(acodec);
    f.ext = "m4a".into();
    f
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), crate::extract::util::enc(id))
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

/// The age a TV or film rating (`TV-14`, `PG-13`, `R`, `16+`) stands for (yt-dlp's `parse_age_limit`).
pub fn age_limit(r: &str) -> Option<u32> {
    crate::extract::sites::batches::b04::theplatform::age_from_rating(r)
}

/// Seconds since 1970, now.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Lowercase hex of `b`.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A number from a JSON string or number.
pub fn jint(v: &Value, path: &[&str]) -> Option<i64> {
    let x = crate::extract::util::jpath(v, path)?;
    x.as_i64().or_else(|| x.as_f64().map(|f| f as i64)).or_else(|| x.as_str()?.trim().parse::<f64>().ok().map(|f| f as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(clean_html("<p>Hi &amp; <b>you</b></p><p>there</p>"), "Hi & you\nthere");
        let h = r#"<div id="livetitle"><span>a</span> b</div><div>z</div>"#;
        assert_eq!(element_by_id(h, "livetitle").as_deref(), Some("<span>a</span> b"));
        assert_eq!(search("x mp3-url = \"u\"", &[r"nope(\d)", r#"mp3-url\s*=\s*"([^"]+)"#]).as_deref(), Some("u"));
        let v = js_object_after("var config = {a: 'x', b: [1,2,],};", r"config\s*=").unwrap();
        assert_eq!(v["a"], "x");
        assert_eq!(v["b"][1], 2);
        let l = item_link("https://a.b/c#x", "2 3");
        assert_eq!(split_item(&l), ("https://a.b/c".into(), Some("2 3".into())));
        assert_eq!(jint(&json!({"a": "12"}), &["a"]), Some(12));
    }

    #[test]
    fn jw() {
        let d = json!({"playlist": [{"title": "T", "sources": [{"file": "/hls.m3u8", "type": "hls"}, {"file": "https://c/x_360.mp4", "type": "mp4", "label": "360p"}]}]});
        let m = jw_media(&d, "abc", "X", "https://p/", "https://c/v/").unwrap();
        assert_eq!(m.id, "abc");
        assert_eq!(m.title, "T");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].url, "https://c/hls.m3u8");
        assert_eq!(m.formats[0].protocol, crate::extract::Protocol::M3u8);
        let m = jw_media(&json!({"file": "https://c/a.mp4", "title": "S"}), "i", "X", "https://p/", "https://p/").unwrap();
        assert_eq!(m.formats[0].url, "https://c/a.mp4");
    }
}
