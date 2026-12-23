//! Helpers shared by the batch-18 sites (podcasts, creators, social, live cams).

use crate::extract::util::{html_unescape, json_after_re, url_ext};
use crate::extract::{Format, Media};
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// A compiled regex, cached by its pattern.
pub fn rx(pat: &str) -> Regex {
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let m = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    g.entry(pat.to_string()).or_insert_with(|| Regex::new(pat).expect("valid pattern")).clone()
}

/// The first capture group of `pat` in `s`.
pub fn search(pat: &str, s: &str) -> Option<String> {
    rx(pat).captures(s).and_then(|c| c.get(1)).map(|m| m.as_str().to_string())
}

/// A Next.js page's `__NEXT_DATA__` JSON.
pub fn next_data(html: &str) -> Option<Value> {
    json_after_re(html, &rx(r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#))
}

/// HTML as plain text: tags dropped, `<br>`/`</p>` as line breaks, entities decoded, blank lines dropped.
pub fn clean_html(s: &str) -> String {
    let t = rx(r"(?i)<br\s*/?>|</p>|</li>").replace_all(s, "\n");
    let t = html_unescape(&rx(r"<[^>]+>").replace_all(&t, ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

/// A podcast enclosure link without the analytics redirect prefixes put in front of it (as yt-dlp's
/// `clean_podcast_url`): `https://chtbl.com/track/X/traffic.megaphone.fm/x.mp3` -> `https://traffic.megaphone.fm/x.mp3`.
pub fn clean_podcast_url(url: &str) -> String {
    let re = rx(
        r"(?:(?:chtbl\.com/track|media\.blubrry\.com|play\.podtrac\.com|chrt\.fm/track|mgln\.ai/e)(?:/[^/.]+)?|(?:dts|www)\.podtrac\.com/(?:pts/)?redirect\.[0-9a-z]{3,4}|flex\.acast\.com|pd(?:cn\.co|st\.fm)/e|[0-9]\.gum\.fm|pscrb\.fm/rss/p)/",
    );
    let u = re.replace_all(url, "").into_owned();
    // `https://https://x` (a prefix whose target kept its own scheme) -> `https://x`.
    let scheme = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match u.split_once("://") {
        Some((s, rest)) if scheme(s) && rest.split_once("://").is_some_and(|(s2, _)| scheme(s2)) => rest.to_string(),
        _ => u,
    }
}

/// An audio file's format: ext and codec guessed from the link (mp3 when unknown), audio only, with `abr` when given.
pub fn audio_format(id: &str, url: &str, abr: Option<f64>) -> Format {
    let ext = url_ext(url).filter(|x| matches!(x.as_str(), "mp3" | "m4a" | "aac" | "mp4" | "ogg" | "oga" | "opus" | "wav" | "flac")).unwrap_or_else(|| "mp3".into());
    let codec = match ext.as_str() {
        "m4a" | "aac" | "mp4" => "aac",
        "ogg" | "oga" => "vorbis",
        "opus" => "opus",
        "wav" => "pcm",
        "flac" => "flac",
        _ => "mp3",
    };
    let ext = if ext == "mp4" { "m4a".to_string() } else { ext };
    let mut f = Format::http(id, url, &ext).audio_only(codec);
    f.abr = abr;
    f
}

/// A bare `Media` with the fields every extractor sets.
pub fn media(extractor: &str, id: &str, title: &str, page: &str) -> Media {
    Media { id: id.into(), title: title.into(), extractor: extractor.into(), webpage_url: page.into(), ..Default::default() }
}

/// A JavaScript object literal as JSON, the common cases yt-dlp's `js_to_json` covers: single-quoted and template
/// strings, unquoted keys, `undefined`/`void 0` as null, `!0`/`!1`, hex numbers, comments and trailing commas.
pub fn js_to_json(js: &str) -> String {
    let c: Vec<char> = js.chars().collect();
    let mut out = String::with_capacity(js.len() + 16);
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '"' || ch == '\'' || ch == '`' {
            let q = ch;
            i += 1;
            out.push('"');
            while i < c.len() && c[i] != q {
                let x = c[i];
                if x == '\\' && i + 1 < c.len() {
                    let n = c[i + 1];
                    match n {
                        '\'' | '`' => out.push(n),
                        'x' if i + 3 < c.len() => {
                            let hex: String = c[i + 2..i + 4].iter().collect();
                            out.push_str(&format!("\\u00{hex}"));
                            i += 2;
                        }
                        '\n' => {}
                        _ => {
                            out.push('\\');
                            out.push(n);
                        }
                    }
                    i += 2;
                    continue;
                }
                match x {
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    _ => out.push(x),
                }
                i += 1;
            }
            out.push('"');
            i += 1;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == ',' {
            let mut j = i + 1;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if j < c.len() && (c[j] == '}' || c[j] == ']') {
                i += 1;
                continue;
            }
        }
        if ch == '!' && (c.get(i + 1) == Some(&'0') || c.get(i + 1) == Some(&'1')) {
            out.push_str(if c[i + 1] == '0' { "true" } else { "false" });
            i += 2;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_' || c[i] == '$') {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            let mut j = i;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if j < c.len() && c[j] == ':' {
                out.push('"');
                out.push_str(&word);
                out.push('"');
            } else {
                match word.as_str() {
                    "true" | "false" | "null" => out.push_str(&word),
                    "void" => {
                        while i < c.len() && (c[i].is_whitespace() || c[i].is_ascii_digit()) {
                            i += 1;
                        }
                        out.push_str("null");
                    }
                    _ => out.push_str("null"),
                }
            }
            continue;
        }
        if ch == '0' && matches!(c.get(i + 1), Some('x') | Some('X')) {
            let start = i + 2;
            let mut j = start;
            while j < c.len() && c[j].is_ascii_hexdigit() {
                j += 1;
            }
            let hex: String = c[start..j].iter().collect();
            out.push_str(&u64::from_str_radix(&hex, 16).unwrap_or(0).to_string());
            i = j;
            continue;
        }
        if ch.is_ascii_digit() || ch == '-' || ch == '.' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '.' || c[i] == '-' || c[i] == '+') {
                i += 1;
            }
            let num: String = c[start..i].iter().collect();
            let mut j = i;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            let num = if num.starts_with('.') { format!("0{num}") } else { num };
            if j < c.len() && c[j] == ':' {
                out.push_str(&format!("\"{num}\""));
            } else {
                out.push_str(&num);
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// The balanced `{...}` object literal that starts at the first `{` after `marker` in `text`, as JSON.
pub fn js_object_after(text: &str, marker: &Regex) -> Option<Value> {
    let m = marker.find(text)?;
    let rest = &text[m.end()..];
    let start = rest.find('{')?;
    let s = &rest[start..];
    let b = s.as_bytes();
    let (mut depth, mut quote, mut i) = (0i32, None::<u8>, 0usize);
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if c == b'\\' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'"' | b'\'' | b'`' => quote = Some(c),
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return serde_json::from_str(&js_to_json(&s[..=i])).ok();
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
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
        assert_eq!(clean_podcast_url("https://play.podtrac.com/npr-510289/edge1.pod.npr.org/a.mp3"), "https://edge1.pod.npr.org/a.mp3");
        assert_eq!(clean_podcast_url("https://cdn.simplecast.com/audio/x.mp3"), "https://cdn.simplecast.com/audio/x.mp3");
    }

    #[test]
    fn js() {
        let v = js_object_after("var episode = {\n  mediaUrl: \"https://x/a.mp3?source=player\",\n  duration: 1818.36, // c\n  uid: 'G1',\n};", &rx(r"var\s+episode\s*=")).unwrap();
        assert_eq!(v["mediaUrl"], "https://x/a.mp3?source=player");
        assert_eq!(v["duration"], 1818.36);
        assert_eq!(v["uid"], "G1");
    }

    #[test]
    fn audio() {
        let f = audio_format("mp3", "https://x/a.mp3?x=1", Some(96.0));
        assert!(f.is_audio_only());
        assert_eq!((f.ext.as_str(), f.acodec.as_deref()), ("mp3", Some("mp3")));
        assert_eq!(audio_format("m", "https://x/a.mp4", None).ext, "m4a");
        assert_eq!(clean_html("<p>a&amp;b<br>c</p><p></p>"), "a&b\nc");
    }
}
