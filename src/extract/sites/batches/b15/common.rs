//! Helpers shared by the batch-15 sites.

use crate::extract::{ExtractError, Http, Result};

/// GET `url` whatever the status: (status, final URL, body). Sends dx's User-Agent and the `--cookies` that apply.
/// For sites whose answer to a refusal tells a sign-in wall (401) from a bot check (403 page).
pub async fn get_status(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<(u16, String, String)> {
    let mut rb = http.client().get(url).header("User-Agent", &http.user_agent).header("Accept-Language", "en-US,en;q=0.9");
    if let Some(c) = http.cookie_header(url) {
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
    let body = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    Ok((status, final_url, body))
}

/// A podcast enclosure link without the analytics redirect prefixes put in front of it (as yt-dlp's
/// `clean_podcast_url`): `https://flex.acast.com/audio.host/x.mp3` -> `https://audio.host/x.mp3`.
pub fn clean_podcast_url(url: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"(?:(?:chtbl\.com/track|media\.blubrry\.com|play\.podtrac\.com|chrt\.fm/track|mgln\.ai/e)(?:/[^/.]+)?|(?:dts|www)\.podtrac\.com/(?:pts/)?redirect\.[0-9a-z]{3,4}|flex\.acast\.com|pd(?:cn\.co|st\.fm)/e|[0-9]\.gum\.fm|pscrb\.fm/rss/p)/",
        )
        .expect("podcast prefix pattern")
    });
    let u = re.replace_all(url, "").into_owned();
    // `https://https://x` (a prefix whose target kept its own scheme) -> `https://x`.
    match u.split_once("://") {
        Some((s, rest)) if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && rest.contains("://") => {
            let (s2, _) = rest.split_once("://").unwrap_or_default();
            if s2.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { rest.to_string() } else { u }
        }
        _ => u,
    }
}

/// Percent-encoding as OAuth 1.0 (RFC 5849 section 3.6) wants it: everything but `A-Z a-z 0-9 - . _ ~`.
pub fn oauth_enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    use sha1::{Digest, Sha1};
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&Sha1::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha1::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

pub fn b64(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in b.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= ch.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto() {
        // RFC 2202 test case 2.
        let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(oauth_enc("a b/c~*"), "a%20b%2Fc~%2A");
    }

    #[test]
    fn podcast_urls() {
        assert_eq!(clean_podcast_url("https://flex.acast.com/audio.guim.co.uk/2026/x.mp3"), "https://audio.guim.co.uk/2026/x.mp3");
        assert_eq!(
            clean_podcast_url("https://www.podtrac.com/pts/redirect.mp3/chtbl.com/track/5899E/traffic.megaphone.fm/HSW.mp3"),
            "https://traffic.megaphone.fm/HSW.mp3"
        );
        assert_eq!(clean_podcast_url("https://play.podtrac.com/npr-510289/edge1.pod.npr.org/a.mp3"), "https://edge1.pod.npr.org/a.mp3");
        assert_eq!(clean_podcast_url("https://sphinx.acast.com/s/e/media.mp3"), "https://sphinx.acast.com/s/e/media.mp3");
    }
}
