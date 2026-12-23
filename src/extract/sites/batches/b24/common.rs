//! Helpers shared by the batch-24 sites.

use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Format, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// A podcast enclosure link without the analytics redirect prefixes put in front of it (as yt-dlp's
/// `clean_podcast_url`): `https://flex.acast.com/audio.host/x.mp3` -> `https://audio.host/x.mp3`.
pub fn clean_podcast_url(url: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let r = re(
        &RE,
        r"(?:(?:chtbl\.com/track|media\.blubrry\.com|play\.podtrac\.com|chrt\.fm/track|mgln\.ai/e)(?:/[^/.]+)?|(?:dts|www)\.podtrac\.com/(?:pts/)?redirect\.[0-9a-z]{3,4}|flex\.acast\.com|pd(?:cn\.co|st\.fm)/e|[0-9]\.gum\.fm|pscrb\.fm/rss/p|tracking\.swap\.fm/track/[^/]+|clrtpod\.com/m)/",
    );
    let u = r.replace_all(url, "").into_owned();
    // `https://https://x` (a prefix whose target kept its own scheme) -> `https://x`.
    match u.split_once("://") {
        Some((s, rest)) if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && rest.contains("://") => {
            let (s2, _) = rest.split_once("://").unwrap_or_default();
            if s2.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { rest.to_string() } else { u }
        }
        _ => u,
    }
}

/// HTML as plain text: `<br>` and `</p>` become line breaks, tags go, entities are decoded, blank lines dropped.
pub fn clean_html(s: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p>").replace_all(s, "\n");
    let t = html_unescape(&re(&TAG, r"<[^>]+>").replace_all(&s, ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// The audio codec a file extension usually carries.
pub fn audio_codec(ext: &str) -> &'static str {
    match ext {
        "m4a" | "aac" | "mp4" => "aac",
        "ogg" | "oga" => "vorbis",
        "opus" => "opus",
        "flac" => "flac",
        "wav" => "pcm",
        _ => "mp3",
    }
}

/// An audio-only file format for a podcast enclosure: tracking prefixes stripped, ext and codec from the link.
pub fn podcast_format(id: &str, url: &str) -> Format {
    let u = clean_podcast_url(url);
    let ext = crate::extract::util::url_ext(&u).filter(|x| (2..=4).contains(&x.len())).unwrap_or_else(|| "mp3".into());
    let id = if id.is_empty() { ext.clone() } else { id.to_string() };
    Format::http(&id, &u, &ext).audio_only(audio_codec(&ext))
}

/// The text of the first capture group of `pat` in `s`.
pub fn search(pat: &str, s: &str) -> Option<String> {
    Regex::new(pat).ok()?.captures(s)?.get(1).map(|m| m.as_str().to_string())
}

/// The inner HTML of the first element whose `class` list holds `class` (nested elements of the same tag counted).
pub fn element_by_class(html: &str, class: &str) -> Option<String> {
    let open = Regex::new(&format!(r#"<([a-zA-Z0-9]+)\s[^>]*\bclass\s*=\s*["'](?:[^"']*\s)?{}(?:\s[^"']*)?["'][^>]*>"#, regex::escape(class))).ok()?;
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

/// The attributes of an HTML tag (`<div a="1" b='2'>`), names lowercased, values unescaped.
pub fn attributes(tag: &str) -> std::collections::HashMap<String, String> {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    re(&ATTR, r#"(?s)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)
        .captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or(c.get(3)).or(c.get(4)).map(|v| v.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), html_unescape(v))
        })
        .collect()
}

/// GET `url` whatever the status: (status, final URL, body). Sends dx's User-Agent and the `--cookies` that apply.
/// A Cloudflare challenge answers BLOCKED.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn podcast_urls() {
        assert_eq!(clean_podcast_url("https://flex.acast.com/audio.guim.co.uk/2026/x.mp3"), "https://audio.guim.co.uk/2026/x.mp3");
        assert_eq!(
            clean_podcast_url("https://www.podtrac.com/pts/redirect.mp3/chtbl.com/track/5899E/traffic.megaphone.fm/HSW.mp3"),
            "https://traffic.megaphone.fm/HSW.mp3"
        );
        assert_eq!(clean_podcast_url("https://sphinx.acast.com/s/e/media.mp3"), "https://sphinx.acast.com/s/e/media.mp3");
        assert_eq!(
            clean_podcast_url("https://pscrb.fm/rss/p/clrtpod.com/m/mgln.ai/e/p1819/traffic.megaphone.fm/IMP.mp3?u=1"),
            "https://traffic.megaphone.fm/IMP.mp3?u=1"
        );
        assert_eq!(clean_podcast_url("https://tracking.swap.fm/track/WyZnd/nbc.simplecastaudio.com/a/default.mp3"), "https://nbc.simplecastaudio.com/a/default.mp3");
        let f = podcast_format("", "https://pdst.fm/e/a.b/c.m4a?x=1");
        assert_eq!((f.url.as_str(), f.ext.as_str(), f.acodec.as_deref()), ("https://a.b/c.m4a?x=1", "m4a", Some("aac")));
    }

    #[test]
    fn html() {
        assert_eq!(clean_html("<p>Hi &amp; <b>you</b></p><p>there</p>"), "Hi & you\nthere");
        let h = r#"<div class="a ln-text-p b"><div>x</div><p>y</p></div><div>z</div>"#;
        assert_eq!(element_by_class(h, "ln-text-p").as_deref(), Some("<div>x</div><p>y</p>"));
        assert_eq!(element_by_class(h, "ln-text").as_deref(), None);
        let a = attributes(r#"<div id="x" data-title="A &amp; B" data-n='2'>"#);
        assert_eq!(a["data-title"], "A & B");
        assert_eq!(a["data-n"], "2");
    }
}
