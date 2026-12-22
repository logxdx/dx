//! NoodleMagazine (`noodlemagazine.com/watch/<id>`, `adult.noodlemagazine.com`), as yt-dlp's NoodleMagazine
//! extractor: the page's `window.playlist` lists the MP4 and HLS sources.

use super::common::{fetch, media, parse_count, rx, unescape};
use crate::extract::util::{date_from_iso, json_after_re, jstr, meta, parse_duration, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn video_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.|adult\.)?noodlemagazine\.com/watch/([0-9_-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = fetch(http, "NoodleMagazine", &url.replacen("http://", "https://", 1), &[]).await?;
    let title = meta(&page, &["og:title"]).map(|t| unescape(&t)).ok_or_else(|| ExtractError::parse("NoodleMagazine: no title"))?;
    let pl = json_after_re(&page, &rx(r"window\.playlist\s*=\s*")).ok_or_else(|| ExtractError::parse("NoodleMagazine: no playlist"))?;
    let base = "https://adult.noodlemagazine.com";
    let mut formats = Vec::new();
    for s in pl["sources"].as_array().into_iter().flatten() {
        let Some(file) = jstr(s, &["file"]) else { continue };
        let u = url_join(base, &file);
        if s["type"] == "hls" {
            formats.push(Format::hls("hls", &u));
            continue;
        }
        let label = jstr(s, &["label"]).unwrap_or_else(|| "mp4".into());
        let ext = jstr(s, &["type"]).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&label, &u, &ext);
        f.height = label.parse().ok();
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("NoodleMagazine: the video has no sources"));
    }
    let mut m = media("noodlemagazine", &id, &title, &final_url);
    m.thumbnail = meta(&page, &["og:image"]).or_else(|| jstr(&pl, &["image"]));
    m.duration = meta(&page, &["video:duration"]).and_then(|d| parse_duration(&d));
    m.description = meta(&page, &["og:description"]).map(|d| unescape(&d).replace(" watch online hight quality video", ""));
    m.tags = meta(&page, &["video:tag"]).map(|t| t.split(", ").map(str::to_string).collect()).unwrap_or_default();
    m.view_count = meta(&page, &["ya:ovs:views_total"]).and_then(|v| parse_count(&v));
    m.like_count = meta(&page, &["ya:ovs:likes"]).and_then(|v| parse_count(&v));
    m.upload_date = meta(&page, &["ya:ovs:upload_date"]).and_then(|d| date_from_iso(&d));
    // The CDN checks where its links are opened from.
    m.http_headers.insert("Referer".into(), final_url.clone());
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://adult.noodlemagazine.com/watch/-67421364_456239604").as_deref(), Some("-67421364_456239604"));
        assert_eq!(video_id("https://noodlemagazine.com/watch/-67421364_456239604").as_deref(), Some("-67421364_456239604"));
        assert!(!matches("https://noodlemagazine.com/video/foo"));
    }
}
