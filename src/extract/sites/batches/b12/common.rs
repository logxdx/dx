//! Small helpers the batch-12 sites share.

use crate::extract::util::html_unescape;
use regex::Regex;
use std::collections::HashMap;

/// `url` with the query parameters `set` added, or replaced where they already exist (yt-dlp's `update_url_query`).
pub fn set_query(url: &str, set: &[(&str, &str)]) -> String {
    let Ok(mut u) = url::Url::parse(url) else { return url.to_string() };
    let mut pairs: Vec<(String, String)> =
        u.query_pairs().filter(|(k, _)| !set.iter().any(|(s, _)| s == k)).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    pairs.extend(set.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    u.query_pairs_mut().clear().extend_pairs(pairs);
    u.to_string()
}

/// `n` random hex digits (device ids some APIs want; not a secret).
pub fn random_hex(n: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    let mut i = 0u64;
    while out.len() < n {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        out.push_str(&format!("{:016x}", h.finish()));
        i += 1;
    }
    out.truncate(n);
    out
}

/// A random UUID (version 4 layout).
pub fn random_uuid() -> String {
    let h = random_hex(32);
    format!("{}-{}-4{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// The attributes of an HTML start tag (`<video data-x="1" ...>`), names lowercased, values unescaped.
pub fn tag_attrs(tag: &str) -> HashMap<String, String> {
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"([a-zA-Z_:][-\w:.]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?"#).unwrap());
    let body = tag.trim_start_matches('<');
    let body = body.split_once(char::is_whitespace).map(|(_, r)| r).unwrap_or("");
    re.captures_iter(body)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|m| html_unescape(m.as_str())).unwrap_or_default();
            (c[1].to_ascii_lowercase(), v)
        })
        .collect()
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

/// `html_unescape`, plus the typographic entities page titles use (`&ndash;`, `&rsquo;`, ...).
pub fn unescape_text(s: &str) -> String {
    let s = html_unescape(s);
    [("&ndash;", "–"), ("&mdash;", "—"), ("&lsquo;", "‘"), ("&rsquo;", "’"), ("&ldquo;", "“"), ("&rdquo;", "”"), ("&hellip;", "…")]
        .iter()
        .fold(s, |acc, (e, c)| acc.replace(e, c))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_update() {
        assert_eq!(set_query("https://a/b?x=1&y=2", &[("y", "3"), ("z", "a b")]), "https://a/b?x=1&y=3&z=a+b");
        assert_eq!(set_query("https://a/b", &[("z", "1")]), "https://a/b?z=1");
    }

    #[test]
    fn text_and_ratings() {
        assert_eq!(unescape_text("Watch &ndash; Clyburn&rsquo;s &amp; more"), "Watch – Clyburn’s & more");
        use crate::extract::sites::batches::b04::theplatform::age_from_rating;
        assert_eq!((age_from_rating("TV-14"), age_from_rating("PG-13"), age_from_rating("TV-G"), age_from_rating("x")), (Some(14), Some(13), Some(0), None));
    }

    #[test]
    fn hmac_rfc2202() {
        assert_eq!(hex(&hmac_sha1(b"Jefe", b"what do ya want for nothing?")), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[test]
    fn ids_and_attrs() {
        assert_eq!(random_hex(40).len(), 40);
        let u = random_uuid();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        let a = tag_attrs(r#"<video data-brightcove-video-id="532" data-account='245' controls class=video-js>"#);
        assert_eq!(a["data-brightcove-video-id"], "532");
        assert_eq!(a["data-account"], "245");
        assert_eq!(a["class"], "video-js");
        assert_eq!(a["controls"], "");
    }
}
