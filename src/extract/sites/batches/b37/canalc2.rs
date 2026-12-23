//! Canal C2 (Strasbourg university TV): `www.canalc2.tv/video/<id>` and the old archive links
//! (`archives-canalc2.u-strasbg.fr/video.asp?idVideo=<id>`). The video page's player `file = "..."` settings, or its
//! HTML5 `<video>`, give the files. RTMP links (the Flash-era player) are left out: dx does not speak RTMP.

use super::common::{html5_formats, re, search, search_html};
use crate::extract::util::{parse_duration, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:(?:www\.)?canalc2\.tv/video/|archives-canalc2\.u-strasbg\.fr/video\.asp\?.*\bidVideo=)(\d+)")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The `file = "<url>"` links of the page's player set-up, without the RTMP ones.
fn player_formats(html: &str) -> Vec<Format> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"file\s*=\s*(?:"([^"]+)"|'([^']+)')"#)
        .captures_iter(html)
        .filter_map(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()))
        .filter(|u| !u.starts_with("rtmp"))
        .enumerate()
        .map(|(i, u)| {
            let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
            if ext == "m3u8" {
                Format::hls("hls", &u)
            } else {
                Format::http(if i == 0 { "http" } else { "http-2" }, &u, &ext)
            }
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("http://www.canalc2.tv/video/{id}");
    let (_, html) = http.get_text(&page, &[]).await?;
    let title = search_html(&html, &[r#"(?s)class="[^"]*col_description[^"]*">.*?<h3>(.+?)</h3>"#])
        .ok_or_else(|| ExtractError::unavailable("Canal C2: video not found"))?;
    let mut formats = player_formats(&html);
    if formats.is_empty() {
        formats = html5_formats(&page, &html);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Canal C2: no playable file (RTMP-only videos are not supported)"));
    }
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "canalc2.tv".into(),
        webpage_url: url.to_string(),
        duration: search(&html, &[r#"id=["']video_duree["'][^>]*>([^<]+)"#]).and_then(|d| parse_duration(&d)),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_page() {
        assert_eq!(video_id("http://www.canalc2.tv/video/12163").as_deref(), Some("12163"));
        assert_eq!(video_id("http://archives-canalc2.u-strasbg.fr/video.asp?idVideo=11427&voir=oui").as_deref(), Some("11427"));
        assert!(!matches("http://www.canalc2.tv/videos"));
        let html = r#"file = "rtmp://vod-flash.u-strasbg.fr:1935/vod/mp4:a.mp4"; file='http://vod-flash.u-strasbg.fr/a.mp4'"#;
        let f = player_formats(html);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].url, "http://vod-flash.u-strasbg.fr/a.mp4");
    }
}
