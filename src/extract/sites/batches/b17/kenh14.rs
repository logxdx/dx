//! Kenh14 videos (`video.kenh14.vn/[video/]<slug>-<id>.chn`) and playlists (`video.kenh14.vn/playlist/<slug>-<id>.chn`).
//! A video page's `VideoStream` element names the MP4 on kenh14cdn.com; its `.json` sidecar adds HLS and DASH, and
//! the kinghub API the metadata.

use crate::extract::util::{date_from_unix, html_unescape, json_ld, meta, parse_duration, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Playlist(String),
}

fn kind(url: &str) -> Option<Kind> {
    let re = crate::extract::util::regex_cached(r"^https?://video\.kenh14\.vn/(playlist/|video/)?[\w-]+-([0-9]+)\.chn(?:[?#]|$)").ok()?;
    let c = re.captures(url)?;
    let id = c[2].to_string();
    Some(if c.get(1).map(|m| m.as_str()) == Some("playlist/") { Kind::Playlist(id) } else { Kind::Video(id) })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The value of attribute `name` in the tag `tag`.
fn attr(tag: &str, name: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(&format!(r#"(?s)\s{}\s*=\s*(?:"([^"]*)"|'([^']*)')"#, regex::escape(name))).ok()?;
    let c = re.captures(tag)?;
    Some(html_unescape(c.get(1).or(c.get(2))?.as_str()))
}

/// The inner HTML of the first element whose class list holds `class` (no nested element of the same tag).
fn by_class(html: &str, class: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(&format!(r#"(?s)<([a-zA-Z0-9]+)[^>]*\sclass="(?:[^"]*\s)?{}(?:\s[^"]*)?"[^>]*>(.*?)</"#, regex::escape(class))).ok()?;
    let c = re.captures(html)?;
    Some(c[2].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, url, &id).await,
        Kind::Playlist(id) => playlist(http, url, &id).await,
    }
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let tag = crate::extract::util::regex_cached(r#"<[a-zA-Z]+\s[^<>]*type="VideoStream"[^<>]*>"#).unwrap().find(&html).map(|m| m.as_str().to_string());
    let tag = tag.ok_or_else(|| ExtractError::unavailable("Kenh14: no video on this page"))?;
    let direct = attr(&tag, "data-vid").filter(|v| !v.is_empty()).ok_or_else(|| ExtractError::unavailable("Kenh14: no video link"))?;
    let file = direct.strip_prefix("kenh14cdn.com/").unwrap_or(&direct);
    let md = http
        .get_json(&format!("https://api.kinghub.vn/video/api/v1/detailVideoByGet?FileName={file}"), &[])
        .await
        .unwrap_or_default();
    let mut formats = vec![Format { preference: Some(1), ..Format::http("http", &format!("https://{direct}"), crate::extract::util::url_ext(&direct).as_deref().unwrap_or("mp4")) }];
    let side = http.get_json(&format!("https://{direct}.json"), &[]).await.unwrap_or_default();
    if let Some(u) = side["hls"].as_str().filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", u));
    }
    if let Some(u) = side["mpd"].as_str().filter(|u| u.starts_with("http")) {
        formats.push(Format::dash("dash", u));
    }
    let clean = |s: String| super::common::clean_html(&s);
    let title = md["title"]
        .as_str()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| meta(&html, &["og:title"]).map(clean))
        .or_else(|| by_class(&html, "vdbw-title").map(clean))
        .unwrap_or_else(|| id.to_string());
    let ts = md["uploadtime"].as_str().and_then(unix_from_iso);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "Kenh14Video".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description"]).map(clean).or_else(|| by_class(&html, "vdbw-sapo").map(clean)).filter(|d| !d.is_empty()),
        thumbnail: meta(&html, &["og:image"]).or_else(|| attr(&tag, "data-thumb")),
        uploader: md["author"].as_str().map(|a| a.trim().to_string()).filter(|a| !a.is_empty()),
        duration: md["duration"].as_str().and_then(parse_duration),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: md["views"].as_u64(),
        tags: meta(&html, &["keywords"]).map(|k| k.split(';').map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

async fn playlist(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let ld = json_ld(&html).into_iter().find(|o| o["name"].is_string() && o["alternateName"].is_string()).unwrap_or_default();
    let detail = html.find(r#"class="category-detail""#).map(|i| &html[i..]).unwrap_or("");
    let title = by_class(detail, "name")
        .map(|t| super::common::clean_html(&t))
        .filter(|t| !t.is_empty())
        .or_else(|| ld["name"].as_str().map(html_unescape))
        .unwrap_or_else(|| id.to_string());
    let mut seen = std::collections::HashSet::new();
    let entries = crate::extract::util::regex_cached(r#"<[a-zA-Z]+\s[^<>]*class="(?:[^"]*\s)?video-item(?:\s[^"]*)?"[^<>]*>"#)
        .unwrap()
        .find_iter(&html)
        .filter_map(|m| attr(m.as_str(), "data-id"))
        .filter(|v| seen.insert(v.clone()))
        .map(|v| Entry { url: format!("https://video.kenh14.vn/video/video-{v}.chn"), id: Some(v), ..Default::default() })
        .collect();
    Ok(Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: "Kenh14Playlist".into(), webpage_url: url.to_string(), entries, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://video.kenh14.vn/video/mo-hop-iphone-14-pro-max-nguon-unbox-therapy-316173.chn"), Some(Kind::Video("316173".into())));
        assert_eq!(kind("https://video.kenh14.vn/video-316174.chn"), Some(Kind::Video("316174".into())));
        assert_eq!(kind("https://video.kenh14.vn/0-344740.chn"), Some(Kind::Video("344740".into())));
        assert_eq!(kind("https://video.kenh14.vn/playlist/tran-tinh-naked-love-mua-2-71.chn"), Some(Kind::Playlist("71".into())));
        assert_eq!(kind("https://kenh14.vn/abc-123.chn"), None);
    }

    #[test]
    fn attrs() {
        let tag = r#"<div class="x" type="VideoStream"
            data-vid="kenh14cdn.com/2022/a.mp4" data-thumb='t.jpg'>"#;
        assert_eq!(attr(tag, "data-vid").as_deref(), Some("kenh14cdn.com/2022/a.mp4"));
        assert_eq!(attr(tag, "data-thumb").as_deref(), Some("t.jpg"));
        assert_eq!(by_class(r#"<p class="a vdbw-sapo b">Hi</p>"#, "vdbw-sapo").as_deref(), Some("Hi"));
    }
}
