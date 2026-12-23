//! Democracy Now! shows and stories (`democracynow.org/shows/<y>/<m>/<d>`, `democracynow.org/<y>/<m>/<d>/<slug>`,
//! the `/es/` Spanish pages and `/embed/show|story/...`), as yt-dlp's Democracynow extractor: the page's
//! `<script type="text/json">` player config gives the MP4, the M4A audio and the captions.

use super::common::{media, rx};
use crate::extract::util::{host, jstr, meta, path_parts, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Subtitle};
use serde_json::Value;

fn page_path(url: &str) -> Option<String> {
    if host(url) != "democracynow.org" {
        return None;
    }
    let p = path_parts(url);
    let mut p: Vec<&str> = p.iter().map(String::as_str).collect();
    if p.first() == Some(&"es") {
        p.remove(0);
    }
    if p.first() == Some(&"embed") && matches!(p.get(1), Some(&"show" | &"story")) {
        p.drain(..2);
    } else if p.first() == Some(&"shows") {
        p.remove(0);
    }
    let num = |s: &&str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    (p.len() >= 3 && p.len() <= 4 && p[..3].iter().all(num) && p[0].len() == 4).then(|| path_parts(url).join("/"))
}

pub fn matches(url: &str) -> bool {
    page_path(url).is_some()
}

fn config(html: &str) -> Option<Value> {
    let c = rx(r#"<script[^>]+type="text/json"[^>]*>\s*(\{[^>]+\})"#).captures(html)?;
    serde_json::from_str(&c[1]).ok()
}

fn formats_of(cfg: &Value, base: &str) -> (Option<String>, Vec<Format>) {
    let mut id = None;
    let mut out = Vec::new();
    for key in ["file", "audio", "video", "high_res_video"] {
        let Some(u) = jstr(cfg, &[key]) else { continue };
        let u = url_join(base, &u);
        let u = u.split('?').next().unwrap_or(&u).to_string();
        if id.is_none() {
            let stem = u.rsplit('/').next().unwrap_or("").rsplit_once('.').map(|(s, _)| s).unwrap_or("");
            id = Some(stem.strip_prefix("dn").unwrap_or(stem).to_string()).filter(|s| !s.is_empty());
        }
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(key, &u, &ext);
        if key == "audio" {
            f = f.audio_only(if ext == "mp3" { "mp3" } else { "aac" });
        }
        if key == "high_res_video" {
            f.preference = Some(1);
        }
        out.push(f);
    }
    (id, out)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let path = page_path(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Democracy Now!: no such show or story"),
        _ => e,
    })?;
    let cfg = config(&html).ok_or_else(|| ExtractError::unavailable("Democracy Now!: no video on this page"))?;
    let (id, formats) = formats_of(&cfg, &page);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Democracy Now!: no media on this page"));
    }
    let title = jstr(&cfg, &["title"]).unwrap_or_else(|| path.clone());
    let mut m = media("democracynow", &id.unwrap_or_else(|| path.replace('/', "-")), &title, &page);
    m.formats = formats;
    m.description = meta(&html, &["og:description", "description"]);
    m.thumbnail = jstr(&cfg, &["image"]);
    if let Some(c) = jstr(&cfg, &["caption_file"]) {
        m.subtitles.entry("en".into()).or_default().push(Subtitle { url: url_join(&page, &c), ext: "vtt".into(), name: None });
    }
    for c in cfg["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["url"]) else { continue };
        let lang = jstr(c, &["language"]).map(|l| l.to_lowercase()).unwrap_or_else(|| "en".into());
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
        m.subtitles.entry(lang).or_default().push(Subtitle { url: url_join(&page, &u), ext, name: None });
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("http://www.democracynow.org/shows/2015/7/3"));
        assert!(matches("http://www.democracynow.org/2015/7/3/this_flag_comes_down_today_bree"));
        assert!(matches("https://www.democracynow.org/es/2015/7/3/this_flag"));
        assert!(matches("https://www.democracynow.org/embed/story/2015/7/3/this_flag"));
        assert!(!matches("https://www.democracynow.org/topics/climate"));
        assert!(!matches("https://www.democracynow.org/"));
    }

    #[test]
    fn parse() {
        let h = r#"<script type="text/json">{"video":"https://d.cachefly.net/flash/dn2015-0703-001.mp4?x=1","high_res_video":"","audio":"https://d.cachefly.net/audio-m4a/dn2015-0703-001.m4a","title":"Daily Show"}</script>"#;
        let cfg = config(h).unwrap();
        let (id, f) = formats_of(&cfg, "https://www.democracynow.org/shows/2015/7/3");
        assert_eq!(id.as_deref(), Some("2015-0703-001"));
        assert_eq!(f.len(), 2);
        assert!(f[0].is_audio_only());
        assert_eq!(f[1].url, "https://d.cachefly.net/flash/dn2015-0703-001.mp4");
    }
}
