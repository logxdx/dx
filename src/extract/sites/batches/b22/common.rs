//! Helpers the sites of batch 22 share: cached regexes, HTML text, HMAC-SHA1, base64, made-up ids, cookie lookup,
//! Nuxt payloads.

use crate::extract::util::html_unescape;
use crate::extract::Http;
use regex::Regex;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// `pattern` compiled once per process.
pub fn rx(pattern: &str) -> Regex {
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
    c.entry(pattern.to_string()).or_insert_with(|| Regex::new(pattern).expect("b22 pattern")).clone()
}

/// The first capture group of the first of `patterns` that matches `text`.
pub fn search(text: &str, patterns: &[&str]) -> Option<String> {
    patterns.iter().find_map(|p| rx(p).captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Text of an HTML fragment: tags dropped, entities decoded, whitespace collapsed (yt-dlp's `clean_html`).
pub fn clean_html(s: &str) -> String {
    let s = rx(r"(?i)<br\s*/?>").replace_all(s, "\n");
    let s = rx(r"(?s)<[^>]*>").replace_all(&s, "");
    let s = html_unescape(&s);
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// HMAC-SHA1 of `msg` under `key`.
pub fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&Sha1::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(msg);
    let mut outer = Sha1::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// Standard base64 (with padding).
pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Milliseconds since 1970, now.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// A pseudo-random number (time and a counter mixed through splitmix64): ids the web players make up per request.
pub fn rand_u64() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let mut z = t ^ CTR.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed).wrapping_add(std::process::id() as u64);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// `n` random characters from `alphabet`.
pub fn rand_str(alphabet: &str, n: usize) -> String {
    let a: Vec<char> = alphabet.chars().collect();
    (0..n).map(|_| a[(rand_u64() % a.len() as u64) as usize]).collect()
}

/// A random UUID (version 4 layout), as web players make one per device or session.
pub fn uuid4() -> String {
    let h = rand_str("0123456789abcdef", 32);
    let v = ["8", "9", "a", "b"][(rand_u64() % 4) as usize];
    format!("{}-{}-4{}-{}{}-{}", &h[0..8], &h[8..12], &h[13..16], v, &h[17..20], &h[20..32])
}

/// The value of cookie `name` that `--cookies` holds for `url` (never logged).
pub fn cookie(http: &Http, url: &str, name: &str) -> Option<String> {
    http.cookie_header(url)?
        .split(';')
        .map(str::trim)
        .find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
        .filter(|v| !v.is_empty())
}

/// `1280x720` (or `..._1280x720_...`) as (width, height); `720p` as (None, 720) (yt-dlp's `parse_resolution`).
pub fn parse_resolution(s: &str) -> (Option<u32>, Option<u32>) {
    if let Some(c) = rx(r"(?:^|[^\d])(\d{2,5})\s*[xX×]\s*(\d{2,5})(?:[^\d]|$)").captures(s) {
        return (c[1].parse().ok(), c[2].parse().ok());
    }
    if let Some(c) = rx(r"(?i)(?:^|[^\d])(\d{3,4})[pi](?:[^\w]|$)").captures(s) {
        return (None, c[1].parse().ok());
    }
    (None, None)
}

/// A `#dx-item=<id>` link's base and id (an entry a page lists that has no link of its own).
pub fn split_item(url: &str) -> (&str, Option<&str>) {
    match url.split_once("#dx-item=") {
        Some((b, id)) if !id.is_empty() => (b, Some(id)),
        _ => (url, None),
    }
}

/// The Nuxt 3 page payload (`<script id="__NUXT_DATA__">`, devalue's flat array) rebuilt into plain JSON, or a
/// Nuxt 2 `window.__NUXT__ = {...}` object written as JSON (yt-dlp's `_search_nuxt_data`, its `data[0]` part).
pub fn nuxt_data(html: &str) -> Option<serde_json::Value> {
    if let Some(raw) = search(html, &[r#"(?s)<script[^>]+id=["']__NUXT_DATA__["'][^>]*>(.*?)</script>"#]) {
        let arr: Vec<serde_json::Value> = serde_json::from_str(&raw).ok()?;
        return Some(devalue(&arr, 0, 0));
    }
    let v = crate::extract::util::json_after_re(html, &rx(r"window\.__NUXT__\s*="))?;
    Some(v.pointer("/data/0").cloned().unwrap_or(v))
}

/// Value `idx` of a devalue flat array, its references followed.
fn devalue(arr: &[serde_json::Value], idx: i64, depth: usize) -> serde_json::Value {
    use serde_json::Value;
    if idx < 0 || depth > 96 {
        return Value::Null;
    }
    let Some(v) = arr.get(idx as usize) else { return Value::Null };
    let r = |x: &Value| x.as_i64().map(|i| devalue(arr, i, depth + 1)).unwrap_or(Value::Null);
    match v {
        Value::Array(a) => match a.first().and_then(|t| t.as_str()) {
            Some("Reactive" | "ShallowReactive" | "Ref" | "ShallowRef" | "NuxtError" | "Island" | "Object") => {
                a.get(1).map(r).unwrap_or(Value::Null)
            }
            Some("EmptyRef" | "EmptyShallowRef" | "null" | "undefined") => Value::Null,
            Some("Date" | "BigInt" | "URL" | "RegExp") => a.get(1).cloned().unwrap_or(Value::Null),
            Some("Set") => Value::Array(a[1..].iter().map(r).collect()),
            Some("Map") => Value::Object(
                a[1..]
                    .chunks(2)
                    .filter_map(|kv| {
                        let k = r(&kv[0]);
                        let k = k.as_str().map(str::to_string).unwrap_or_else(|| k.to_string());
                        Some((k, r(kv.get(1)?)))
                    })
                    .collect(),
            ),
            _ => Value::Array(a.iter().map(r).collect()),
        },
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), r(x))).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nuxt3_payload() {
        let html = r#"<script type="application/json" id="__NUXT_DATA__" data-ssr="true">[["Reactive",1],{"data":2},{"videoData":3},{"title":4,"tags":5},"Hello",["Set",4]]</script>"#;
        let v = nuxt_data(html).unwrap();
        assert_eq!(v.pointer("/data/videoData/title").and_then(|t| t.as_str()), Some("Hello"));
        assert_eq!(v.pointer("/data/videoData/tags/0").and_then(|t| t.as_str()), Some("Hello"));
    }

    #[test]
    fn hmac_rfc2202() {
        let mac = hmac_sha1(b"key", b"The quick brown fox jumps over the lazy dog");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "de7c9b85b8b78aa6bc8a7a36f70a90701c9db4d9");
    }

    #[test]
    fn helpers() {
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64(b"fooba"), "Zm9vYmE=");
        assert_eq!(b64(b"foob"), "Zm9vYg==");
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_eq!(parse_resolution("1280x720"), (Some(1280), Some(720)));
        assert_eq!(parse_resolution("https://x/v_720p.mp4"), (None, Some(720)));
        assert_eq!(split_item("https://a/b#dx-item=12"), ("https://a/b", Some("12")));
    }
}
