//! Fox News and Fox Business: video pages (`foxnews.com/video/<id>`, `video.foxnews.com/v/<id>`, the
//! `video-embed.html?video_id=` player, the same on foxbusiness.com) through Fox's video-player API (an Akamai AMP
//! feed), and articles, whose JSON-LD and players name the video id.

use crate::extract::sites::amp;
use crate::extract::util::{host, json_ld, jstr, meta, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use regex::Regex;
use std::sync::OnceLock;

fn is_fox(h: &str) -> bool {
    matches!(h, "foxnews.com" | "foxbusiness.com" | "video.foxnews.com" | "video.foxbusiness.com" | "video.insider.foxnews.com" | "insider.foxnews.com")
}

fn is_id(s: &str) -> bool {
    s.len() >= 6 && s.chars().all(|c| c.is_ascii_digit())
}

/// The video id of a video page or player link.
fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    if !is_fox(&h) {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["v", "video-embed.html" | "embed.js", ..] => query_param(url, "video_id").or_else(|| query_param(url, "id")).filter(|i| is_id(i)),
        ["v", id, ..] | ["video", id, ..] => Some(id.to_string()).filter(|i| is_id(i)),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || is_article(url)
}

fn is_article(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    matches!(h.as_str(), "foxnews.com" | "foxbusiness.com" | "insider.foxnews.com")
        && p.len() >= 2
        && !matches!(p[0].as_str(), "v" | "video" | "shows" | "category" | "person" | "live-tv")
}

async fn video(http: &Http, id: &str, site: &str, page: Option<&str>) -> Result<Extracted> {
    // Fox Business videos are only in its own API.
    let api_host = if site == "foxbusiness.com" { "api.foxbusiness.com" } else { "api.foxnews.com" };
    let api = format!("https://{api_host}/v3/video-player/{id}?callback=uid_{id}");
    let (_, text) = http.get_text(&api, &[]).await?;
    let feed = amp::strip_jsonp(&text).ok_or_else(|| ExtractError::parse("Fox News: the video feed isn't JSON"))?;
    let page_url = format!("https://www.{site}/video/{id}");
    let mut m = amp::media_from(&feed, id, "foxnews", &page_url)?;
    // The video page's JSON-LD names the progressive MP4 Fox keeps of each video. It is preferred: one file with
    // its sound, where the HLS ladder keeps the sound in a separate rendition.
    let mut mp4 = page.and_then(|h| progressive_mp4(h, &m));
    if mp4.is_none() {
        if let Ok((_, h)) = http.get_text(&page_url, &[]).await {
            mp4 = progressive_mp4(&h, &m);
        }
    }
    if let Some(mp4) = mp4 {
        let mut f = Format::http("mp4", &mp4, "mp4");
        f.preference = Some(1);
        m.formats.insert(0, f);
    }
    Ok(Extracted::Video(m))
}

/// The `.../media/v1/pmp4/.../main.mp4` file of this video (its HLS link names the same media uuid).
fn progressive_mp4(html: &str, m: &crate::extract::Media) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"https?://[a-z0-9.]*fox(?:news|business)\.com/media/v1/pmp4/static/clear/(\d+)/([0-9a-f-]{36})/[0-9a-f-]{36}/main\.mp4"#).unwrap());
    re.captures_iter(html)
        .find(|c| m.formats.iter().any(|f| f.url.contains(&c[2])))
        .map(|c| c[0].replacen("http://", "https://", 1))
}

/// The video ids an article's JSON-LD `VideoObject`s and players name, in page order. Links to other videos (the
/// "watch more" rails) are not counted.
fn article_videos(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?:data-video-id=["']|video\.fox(?:news|business)\.com/v/(?:video-embed\.html\?(?:[^"'>]*&)?video_id=|embed\.js\?(?:[^"'>]*&)?id=))(\d{6,})"#).unwrap()
    });
    let mut ids: Vec<String> = Vec::new();
    for item in json_ld(html) {
        if jstr(&item, &["@type"]).as_deref() != Some("VideoObject") {
            continue;
        }
        if let Some(id) = jstr(&item, &["@id"]).or_else(|| jstr(&item, &["contentUrl"])).and_then(|u| video_id(&u)) {
            ids.push(id);
        }
    }
    ids.extend(re.captures_iter(html).map(|c| c[1].to_string()));
    let mut seen = std::collections::HashSet::new();
    ids.retain(|i| seen.insert(i.clone()));
    ids
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let site = if host(url).contains("foxbusiness") { "foxbusiness.com" } else { "foxnews.com" };
    if let Some(id) = video_id(url) {
        return video(http, &id, site, None).await;
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let ids = article_videos(&html);
    match ids.as_slice() {
        [] => Err(ExtractError::unavailable("Fox News: no video in this article")),
        [one] => video(http, one, site, Some(&html)).await,
        _ => Ok(Extracted::Playlist(Playlist {
            id: path_parts(&page_url).last().cloned().unwrap_or_default(),
            title: meta(&html, &["og:title"]).unwrap_or_default(),
            extractor: "foxnews:article".into(),
            webpage_url: page_url,
            uploader: None,
            entries: ids
                .into_iter()
                .map(|id| Entry { url: format!("https://www.{site}/video/{id}"), id: Some(id), ..Default::default() })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_article_players() {
        assert_eq!(video_id("https://www.foxnews.com/video/6328632286112").as_deref(), Some("6328632286112"));
        assert_eq!(video_id("https://video.foxnews.com/v/6320653836112").as_deref(), Some("6320653836112"));
        assert_eq!(
            video_id("http://video.insider.foxnews.com/v/video-embed.html?video_id=5099377331001&autoplay=true").as_deref(),
            Some("5099377331001")
        );
        assert_eq!(video_id("http://video.foxbusiness.com/v/4442309889001").as_deref(), Some("4442309889001"));
        assert!(is_article("https://www.foxnews.com/politics/some-story-slug"));
        assert!(!is_article("https://www.foxnews.com/politics"));
        let html = r#"<script type="application/ld+json">{"@graph":[{"@type":"VideoObject","@id":"https://www.foxnews.com/video/6410002692112#video"}]}</script>
            <div data-video-id="6385000000112"></div><iframe src="//video.foxnews.com/v/video-embed.html?video_id=6385000000999&d=x">
            <a href="https://www.foxnews.com/video/6385000000777">"#;
        assert_eq!(article_videos(html), vec!["6410002692112", "6385000000112", "6385000000999"]);
        let m = crate::extract::Media {
            formats: vec![Format::hls("hls", "https://manifest.prod.boltdns.net/manifest/v1/hls/v4/clear/694940094001/6f51df8c-29cc-4ff6-ab0a-44392574c6ea/10s/master.m3u8")],
            ..Default::default()
        };
        let html = r#""embedUrl":"http://vod.foxnews.com/media/v1/pmp4/static/clear/694940094001/00000000-29cc-4ff6-ab0a-44392574c6ea/c6ed9ec9-9e1e-4079-9a8e-425fc8d802fb/main.mp4",
            "embedUrl":"http://vod.foxnews.com/media/v1/pmp4/static/clear/694940094001/6f51df8c-29cc-4ff6-ab0a-44392574c6ea/c6ed9ec9-9e1e-4079-9a8e-425fc8d802fb/main.mp4""#;
        assert_eq!(
            progressive_mp4(html, &m).as_deref(),
            Some("https://vod.foxnews.com/media/v1/pmp4/static/clear/694940094001/6f51df8c-29cc-4ff6-ab0a-44392574c6ea/c6ed9ec9-9e1e-4079-9a8e-425fc8d802fb/main.mp4")
        );
    }
}
