//! 24 Channel (Ukraine) video player (`24tv.ua/news/showPlayer.do?objectId=<id>&videoUrl=...`): the player page's
//! `vPlayConfig.sources = [...]` (HLS or plain files) and `vPlayConfig` poster. The site sits behind Cloudflare's
//! challenge from many networks, which dx answers with BLOCKED.

use crate::extract::util::{html_title, jstr, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://24tv\.ua/news/showPlayer\.do.*?(?:\?|&)objectId=(\d+)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// Turns the JavaScript object literal subset the player uses (unquoted keys, single quotes) into JSON.
fn js_to_json(s: &str) -> String {
    static KEY: OnceLock<Regex> = OnceLock::new();
    static SQ: OnceLock<Regex> = OnceLock::new();
    static TRAIL: OnceLock<Regex> = OnceLock::new();
    let sq = SQ.get_or_init(|| Regex::new(r"'((?:[^'\\]|\\.)*)'").unwrap());
    let s = sq.replace_all(s, |c: &regex::Captures| format!("\"{}\"", c[1].replace('"', "\\\"").replace("\\'", "'")));
    let key = KEY.get_or_init(|| Regex::new(r#"([{,]\s*)([A-Za-z_$][\w$]*)\s*:"#).unwrap());
    let s = key.replace_all(&s, "$1\"$2\":");
    let trail = TRAIL.get_or_init(|| Regex::new(r",\s*([}\]])").unwrap());
    trail.replace_all(&s, "$1").into_owned()
}

fn sources(html: &str) -> Vec<Format> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?s)vPlayConfig\.sources\s*=\s*(\[\{.+?\}\s*\])").unwrap());
    let mut out = Vec::new();
    for c in re.captures_iter(html) {
        let Ok(list) = serde_json::from_str::<Value>(&js_to_json(&c[1])) else { continue };
        for s in list.as_array().into_iter().flatten() {
            let Some(src) = jstr(s, &["src"]) else { continue };
            let ty = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
            let n = out.len();
            if ty.contains("mpegurl") || url_ext(&src).as_deref() == Some("m3u8") {
                out.push(Format::hls(&format!("hls-{n}"), &src));
            } else {
                let ext = url_ext(&src).unwrap_or_else(|| "mp4".into());
                out.push(Format::http(&format!("http-{n}"), &src, &ext));
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let formats = sources(&html);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("24tv.ua: the player gave no sources"));
    }
    static CONFIG: OnceLock<Regex> = OnceLock::new();
    let poster = CONFIG
        .get_or_init(|| Regex::new(r"var\s*vPlayConfig\s*=\s*\{[^}]*?poster\s*:\s*['\x22]([^'\x22]+)").unwrap())
        .captures(&html)
        .map(|c| c[1].to_string());
    Ok(Extracted::Video(Media {
        title: meta(&html, &["og:title", "twitter:title"]).or_else(|| html_title(&html)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "24tv.ua".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description"]),
        thumbnail: poster.or_else(|| meta(&html, &["og:image"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://24tv.ua/news/showPlayer.do?objectId=2074790&videoUrl=2022/07/2074790&w=640&h=360").as_deref(), Some("2074790"));
        assert_eq!(video_id("https://24tv.ua/news/showPlayer.do?videoUrl=2022/07/2074790&objectId=2074790&w=640&h=360").as_deref(), Some("2074790"));
        assert!(!matches("https://24tv.ua/vipalyuyut-nashi-mista-sela-dsns-pokazali-motoroshni-naslidki_n1883966"));
    }

    #[test]
    fn player_sources() {
        let html = r#"<script>var vPlayConfig = {poster: 'https://24tv.ua/p.jpg', autoplay: false};
            vPlayConfig.sources = [{src: 'https://cdn.24tv.ua/v/2074790/index.m3u8', type: 'application/x-mpegURL',},
              {src: "https://cdn.24tv.ua/v/2074790.mp4", type: "video/mp4"}];</script>"#;
        let f = sources(html);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "hls-0");
        assert_eq!(f[1].ext, "mp4");
    }
}
