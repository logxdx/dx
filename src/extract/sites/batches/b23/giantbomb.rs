//! Giant Bomb videos and shows (`giantbomb.com/videos/<slug>/<id>/`, `/shows/<slug>/<id>`): the page's `data-video`
//! attribute holds the video's streams (progressive MP4 and HLS; the Flash-era f4m ones are left out), or a YouTube id
//! for videos that only live there.

use super::common::{page, re};
use crate::extract::util::{html_unescape, jnum, jstr, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?giantbomb\.com/(?:videos|shows)/[^/?#]+/(\d+-\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

const QUALITIES: [&str; 6] = ["f4m_low", "progressive_low", "f4m_high", "progressive_high", "f4m_hd", "progressive_hd"];

fn formats(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (id, u) in video["videoStreams"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        let ext = url_ext(u).unwrap_or_default();
        if id == "f4m_stream" || ext == "f4m" {
            continue;
        }
        if ext == "m3u8" {
            out.push(Format::hls("hls", u));
            continue;
        }
        let mut f = Format::http(id, u, if ext.is_empty() { "mp4" } else { &ext });
        f.preference = QUALITIES.iter().position(|q| q == id).map(|p| p as i32);
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, "Giant Bomb").await?;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let raw = re(&RE, r#"data-video="([^"]+)""#).captures(&html).ok_or_else(|| ExtractError::unavailable("Giant Bomb: no video on this page"))?;
    let video: Value = serde_json::from_str(&html_unescape(&raw[1])).map_err(|_| ExtractError::parse("Giant Bomb: bad video data"))?;
    let formats = formats(&video);
    if formats.is_empty() {
        if let Some(yt) = jstr(&video, &["youtubeID"]).filter(|y| !y.is_empty()) {
            return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
        }
        return Err(ExtractError::unavailable("Giant Bomb: no stream for this video (premium videos need --cookies)"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title"]).unwrap_or(id),
        extractor: "GiantBomb".into(),
        webpage_url: url.into(),
        description: meta(&html, &["og:description", "description"]),
        thumbnail: meta(&html, &["og:image"]),
        duration: jnum(&video, &["lengthSeconds"]).or_else(|| jstr(&video, &["lengthSeconds"]).and_then(|s| s.parse().ok())),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_streams() {
        assert_eq!(video_id("http://www.giantbomb.com/videos/quick-look-destiny-the-dark-below/2300-9782/").as_deref(), Some("2300-9782"));
        assert_eq!(video_id("https://www.giantbomb.com/shows/ben-stranding/2970-20212").as_deref(), Some("2970-20212"));
        assert!(!matches("https://www.giantbomb.com/videos/"));
        let v = json!({"videoStreams":{"f4m_stream":"https://x/a.f4m","progressive_low":"https://x/low.mp4","progressive_hd":"https://x/hd.mp4","hls":"https://x/a.m3u8"}});
        let f = formats(&v);
        assert_eq!(f.len(), 3);
        let hd = f.iter().find(|f| f.format_id == "progressive_hd").unwrap();
        assert_eq!(hd.preference, Some(5));
    }
}
