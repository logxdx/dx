//! Small helpers the batch-09 sites share.

use crate::extract::util::{html_unescape, json_after_re};
use crate::extract::{ExtractError, Http, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// The honest User-Agent for sites whose CDN refuses a browser User-Agent from a non-browser client (BuzzFeed, IGN).
pub const DX_UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

/// A Next.js page's `__NEXT_DATA__` JSON.
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    json_after_re(html, RE.get_or_init(|| Regex::new(r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#).unwrap()))
}

/// The value of attribute `name` in the HTML tag `tag` (unescaped).
pub fn attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?is)\s{}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#, regex::escape(name))).ok()?;
    let c = re.captures(tag)?;
    Some(html_unescape(c.get(1).or(c.get(2)).or(c.get(3))?.as_str()))
}

/// A protocol-relative link made absolute.
pub fn abs(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u.to_string()
    }
}

/// `v` as a string, whether the JSON holds it as a string or a number.
pub fn str_or_num(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The first object (depth first) inside `v` for which `pred` holds.
pub fn find_object<'a>(v: &'a Value, pred: &dyn Fn(&Value) -> bool) -> Option<&'a Value> {
    match v {
        Value::Object(m) => {
            if pred(v) {
                return Some(v);
            }
            m.values().find_map(|x| find_object(x, pred))
        }
        Value::Array(a) => a.iter().find_map(|x| find_object(x, pred)),
        _ => None,
    }
}

/// A random version-4 UUID (a device id some APIs want), from the standard library's randomly seeded hasher.
pub fn random_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 16];
    for (i, chunk) in b.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// POST a JSON body and read the answer as JSON whatever the status (APIs that explain a refusal in JSON).
pub async fn post_json_status(http: &Http, url: &str, body: &Value, headers: &[(&str, &str)]) -> Result<(u16, Value)> {
    let mut rb = http
        .client()
        .post(url)
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "application/json")
        .body(body.to_string());
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let r = rb.send().await.map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    if r.headers().get("cf-mitigated").and_then(|v| v.to_str().ok()) == Some("challenge") {
        return Err(ExtractError::blocked(&crate::extract::util::host(url)));
    }
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    match serde_json::from_str(&text) {
        Ok(v) => Ok((status, v)),
        Err(_) if status >= 400 => Err(ExtractError::new("HTTP_STATUS", format!("{url} answered {status}"))),
        Err(e) => Err(ExtractError::parse(format!("{url}: not JSON ({e})"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(attr(r#"<div data-x="a &amp; b" id='y'>"#, "data-x").as_deref(), Some("a & b"));
        assert_eq!(attr(r#"<div data-x="a" id='y'>"#, "id").as_deref(), Some("y"));
        assert_eq!(abs("//a.com/x"), "https://a.com/x");
        let v = serde_json::json!({"a": [{"b": 1}, {"flavors": [], "title": "t"}]});
        assert_eq!(find_object(&v, &|o| o.get("flavors").is_some()).and_then(|o| o["title"].as_str()), Some("t"));
        assert_eq!(str_or_num(&serde_json::json!(5)).as_deref(), Some("5"));
        let n = next_data(r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"a":1}}</script>"#).unwrap();
        assert_eq!(n["props"]["a"], 1);
        let u = random_uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert_ne!(u, random_uuid());
    }
}
