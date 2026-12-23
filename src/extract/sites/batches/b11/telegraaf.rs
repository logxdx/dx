//! De Telegraaf (`telegraaf.nl/video/<article id>/...`): the article's video id from the Telegraaf app's GraphQL API
//! (or the page itself), then the TMG video playlist (`content.tmgvideo.nl`) with its HLS/DASH manifests and MP4
//! files. The web pages sit behind a Cloudflare bot check, which dx doesn't solve.

use super::common::search;
use crate::extract::util::{abs_url, date_from_unix, host, jnum, jstr, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn article_id(url: &str) -> Option<String> {
    if host(url) != "telegraaf.nl" {
        return None;
    }
    let p = path_parts(url);
    (p.first().map(String::as_str) == Some("video")).then_some(())?;
    let id = p.get(1)?;
    (id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty()).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

fn formats_from(item: &Value) -> Vec<Format> {
    let mut formats = Vec::new();
    for loc in item["locations"]["adaptive"].as_array().into_iter().flatten() {
        let Some(u) = jstr(loc, &["src"]).map(|u| abs_url(&u)) else { continue };
        match url_ext(&u).as_deref() {
            Some("m3u8") => formats.push(Format::hls("hls", &u)),
            Some("mpd") => {
                let mut f = Format::dash("dash", &u);
                f.preference = Some(-1);
                formats.push(f);
            }
            _ => {}
        }
    }
    for loc in item["locations"]["progressive"].as_array().into_iter().flatten() {
        let Some(u) = jstr(loc, &["sources", "0", "src"]).map(|u| abs_url(&u)) else { continue };
        let label = jstr(loc, &["label"]);
        let mut f = Format::http(&label.map(|l| format!("http-{l}")).unwrap_or_else(|| "http".into()), &u, "mp4");
        f.width = jnum(loc, &["width"]).map(|n| n as u32);
        f.height = jnum(loc, &["height"]).map(|n| n as u32);
        formats.push(f);
    }
    formats
}

/// `2019-11-03 18:25:27` (Dutch local time, given as UTC by yt-dlp too) as a Unix time.
fn parse_created(s: &str) -> Option<i64> {
    crate::extract::util::unix_from_iso(&format!("{}Z", s.replace(' ', "T")))
}

async fn video_id(http: &Http, url: &str, article: &str) -> Result<String> {
    let query = format!("{{ article(uid: {article}) {{ videos {{ videoId }} }} }}");
    let api = format!("https://app.telegraaf.nl/graphql?query={}", crate::extract::util::enc(&query));
    if let Ok(v) = http.get_json(&api, &[("User-Agent", "De Telegraaf/6.8.11 (Android 11; en_US)")]).await {
        if let Some(id) = jstr(&v, &["data", "article", "videos", "0", "videoId"]) {
            return Ok(id);
        }
    }
    // The app API is gone; the page names the video too, when it lets dx in.
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| {
        if e.code == "HTTP_FORBIDDEN" {
            ExtractError::blocked("telegraaf.nl")
        } else {
            e
        }
    })?;
    if html.contains("<title>Just a moment...</title>") {
        return Err(ExtractError::blocked("telegraaf.nl"));
    }
    search(&html, &[r#""videoId"\s*:\s*"([A-Za-z0-9_-]{8,})""#, r#"tmgvideo\.nl/playlist/item=([A-Za-z0-9_-]+)"#, r#"data-video-id="([A-Za-z0-9_-]{8,})""#])
        .ok_or_else(|| ExtractError::unavailable("De Telegraaf: no video in this article"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let article = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let vid = video_id(http, url, &article).await?;
    let pl = http.get_json(&format!("https://content.tmgvideo.nl/playlist/item={vid}/playlist.json"), &[]).await?;
    let item = &pl["items"][0];
    let formats = formats_from(item);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("De Telegraaf: no streams for this video"));
    }
    let ts = jstr(item, &["datecreated"]).and_then(|d| parse_created(&d));
    Ok(Extracted::Video(Media {
        id: vid.clone(),
        title: jstr(item, &["title"]).unwrap_or(vid),
        extractor: "Telegraaf".into(),
        webpage_url: url.to_string(),
        description: jstr(item, &["description"]),
        duration: jnum(item, &["duration"]),
        thumbnail: jstr(item, &["poster"]).map(|u| abs_url(&u)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: item["live"].as_bool(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_playlist() {
        assert_eq!(article_id("https://www.telegraaf.nl/video/734366489/historisch-scheepswrak-slaat-na-100-jaar-los").as_deref(), Some("734366489"));
        assert!(article_id("https://www.telegraaf.nl/nieuws/734366489/x").is_none());
        assert_eq!(parse_created("2019-11-03 18:25:27"), Some(1572805527));
        let item = serde_json::json!({"locations": {"progressive": [{"label": "720p", "height": 720, "width": 1280, "sources": [{"type": "video/mp4", "src": "https://media.tmgvideo.nl/a.mp4"}]}],
            "adaptive": [{"type": "application/dash+xml", "src": "https://media.tmgvideo.nl/a.mpd?v=1"}, {"type": "application/x-mpegURL", "src": "https://media.tmgvideo.nl/a.m3u8"}]}});
        let f = formats_from(&item);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["dash", "hls", "http-720p"]);
        assert_eq!(f[2].height, Some(720));
    }
}
