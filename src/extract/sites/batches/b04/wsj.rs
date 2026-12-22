//! The Wall Street Journal and Barron's: videos (`wsj.com/video/.../<GUID>`, the `video-api.wsj.com` player) from
//! WSJ's video API (HLS ladder and MP4 files); articles (`wsj.com/articles/<slug>`) through the video they embed.
//! Article pages sit behind a bot check (DataDome) that dx doesn't solve, so those often answer `BLOCKED`.

use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(?:https?://video-api\.wsj\.com/api-video/player/iframe\.html\?.*?\bguid=|https?://(?:www\.)?(?:wsj|barrons)\.com/video/(?:[^/]+/)+|wsj:)([a-fA-F0-9-]{36})").unwrap()
    });
    re.captures(url).map(|c| c[1].to_string())
}

fn is_article(url: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^https?://(?:www\.)?wsj\.com/(?:articles|opinion)/[^/?#&]+").unwrap()).is_match(url)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || is_article(url)
}

/// `M/D/YYYY h:mm:ss AM` → `YYYYMMDD`.
fn us_date(s: &str) -> Option<String> {
    let d = s.split_whitespace().next()?;
    let mut p = d.split('/');
    let (m, day, y): (u32, u32, u32) = (p.next()?.parse().ok()?, p.next()?.parse().ok()?, p.next()?.parse().ok()?);
    Some(format!("{y:04}{m:02}{day:02}"))
}

fn media_from(info: &Value, id: &str) -> Result<Media> {
    let mut formats = Vec::new();
    if let Some(h) = jstr(info, &["hls"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &h));
    }
    for v in info["videoMP4List"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let tbr = jnum(v, &["bitrate"]);
        let mut f = Format::http(&tbr.map(|t| format!("http-{}", t as u64)).unwrap_or_else(|| "http".into()), &u, "mp4");
        f.tbr = tbr;
        f.width = jnum(v, &["width"]).map(|x| x as u32);
        f.height = jnum(v, &["height"]).map(|x| x as u32);
        f.fps = jnum(v, &["fps"]);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("WSJ: this video has no playable stream"));
    }
    let thumbnails: Vec<Thumbnail> = info["thumbnailList"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some(Thumbnail { url: jstr(t, &["url"])?, width: jnum(t, &["width"]).map(|x| x as u32), height: jnum(t, &["height"]).map(|x| x as u32) }))
        .collect();
    Ok(Media {
        id: id.to_string(),
        title: jstr(info, &["name"]).or_else(|| jstr(info, &["titletag"])).unwrap_or_else(|| id.to_string()),
        extractor: "WSJ".into(),
        webpage_url: format!("https://video-api.wsj.com/api-video/player/iframe.html?guid={id}"),
        description: jstr(info, &["description"]),
        uploader: jstr(info, &["author"]).filter(|s| !s.is_empty()),
        uploader_id: jstr(info, &["editor"]).filter(|s| !s.is_empty()),
        duration: jnum(info, &["duration"]).or_else(|| jstr(info, &["duration"]).and_then(|d| d.parse().ok())),
        upload_date: jstr(info, &["formattedCreationDate"]).and_then(|d| us_date(&d)),
        tags: info["keywords"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_string)).collect(),
        thumbnail: thumbnails.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    })
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let api = format!(
        "https://video-api.wsj.com/api-video/find_all_videos.asp?type=guid&count=1&query={id}&fields=type,hls,videoMP4List,thumbnailList,author,formattedCreationDate,keywords,editor,name,titletag,description,duration"
    );
    let d = http.get_json(&api, &[]).await?;
    let info = d.pointer("/items/0").filter(|v| v.is_object()).ok_or_else(|| ExtractError::unavailable(format!("WSJ: no video {id}")))?;
    Ok(Extracted::Video(media_from(info, id)?))
}

/// The video GUID an article page names.
fn article_video(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?:id=["']video|video-|iframe\.html\?guid=|data-src=["'])([a-fA-F0-9-]{36})"#).unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = video_id(url) {
        return video(http, &id).await;
    }
    let (_, html) = http.get_text(url, &[]).await?;
    let id = article_video(&html).ok_or_else(|| ExtractError::unavailable("WSJ: no video in this article"))?;
    video(http, &id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_api() {
        assert_eq!(
            video_id("http://video-api.wsj.com/api-video/player/iframe.html?guid=1BD01A4C-BFE8-40A5-A42F-8A8AF9898B1A").as_deref(),
            Some("1BD01A4C-BFE8-40A5-A42F-8A8AF9898B1A")
        );
        assert!(video_id("http://www.wsj.com/video/can-alphabet-build-a-smarter-city/359DDAA8-9AC1-489C-82E6-0429C1E430E0.html").is_some());
        assert!(video_id("http://www.barrons.com/video/capitalism-deserves-more-respect-from-millennials/F301217E-6F46-43AE-B8D2-B7180D642EE9.html").is_some());
        assert!(video_id("https://www.wsj.com/video/series/a-brief-history-of/the-modern-cell-carrier-how-we-got-here/980E2187-401D-48A1-B82B-1486CEE06CB9").is_some());
        assert!(matches("https://www.wsj.com/articles/dont-like-china-no-pandas-for-you-1490366939?"));
        assert!(matches("https://www.wsj.com/opinion/hamas-hostages-caskets-bibas-family-israel-gaza-29da083b"));
        assert!(!matches("https://www.wsj.com/news/markets"));
        assert_eq!(us_date("2/2/2015 6:47:40 PM").as_deref(), Some("20150202"));
        let info = serde_json::json!({"name": "Rex Ryan", "duration": "90", "author": "jdesai", "editor": "jdesai", "formattedCreationDate": "2/2/2015 6:47:40 PM",
            "hls": "https://m.wsj.net/a.m3u8", "videoMP4List": [{"url": "https://m.wsj.net/a_2564k.mp4", "bitrate": 2564, "width": 1280, "height": 720, "fps": 29.97}],
            "thumbnailList": [{"url": "https://m/t.jpg", "width": 1280, "height": 720}]});
        let m = media_from(&info, "1BD01A4C-BFE8-40A5-A42F-8A8AF9898B1A").unwrap();
        assert_eq!((m.duration, m.upload_date.as_deref(), m.formats.len()), (Some(90.0), Some("20150202"), 2));
        assert_eq!(m.formats[1].format_id, "http-2564");
        assert_eq!(article_video(r#"<div id="video4B13FA62-1D8C-45DB-8EA1-4105CB20B362">"#).as_deref(), Some("4B13FA62-1D8C-45DB-8EA1-4105CB20B362"));
    }
}
