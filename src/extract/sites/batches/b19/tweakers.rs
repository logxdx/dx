//! Tweakers videos (`tweakers.net/video/<id>/<slug>.html`): the site's own player playlist (progressive MP4s) when it
//! has one; videos the page now plays from YouTube go to dx's YouTube extractor.

use super::common::search;
use crate::extract::util::{jnum, jstr, mime_ext, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str() != Some("tweakers.net") {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("video") {
        return None;
    }
    let id: String = p.get(1)?.chars().take_while(char::is_ascii_digit).collect();
    (!id.is_empty()).then_some(id)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn formats(item: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for loc in item.pointer("/locations/progressive").and_then(Value::as_array).into_iter().flatten() {
        let label = jstr(loc, &["label"]).unwrap_or_else(|| "mp4".into());
        for s in loc["sources"].as_array().into_iter().flatten() {
            let Some(src) = jstr(s, &["src"]) else { continue };
            let ext = jstr(s, &["type"]).and_then(|t| mime_ext(&t).map(str::to_string)).or_else(|| url_ext(&src)).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&label, &src, &ext);
            f.width = jnum(loc, &["width"]).map(|x| x as u32);
            f.height = jnum(loc, &["height"]).map(|x| x as u32);
            out.push(f);
        }
    }
    out
}

/// Tweakers' WAF (DPG Media's Akamai) refuses some clients with a 403 "Access Denied" page: a bot check.
fn waf(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" {
        ExtractError::blocked("Tweakers")
    } else {
        e
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://tweakers.net/video/s1playlist/{id}/1920/1080/playlist.json");
    if let Ok(d) = http.get_json(&api, &[]).await {
        if let Some(item) = d.pointer("/items/0") {
            let formats = formats(item);
            if !formats.is_empty() {
                return Ok(Extracted::Video(Media {
                    title: jstr(item, &["title"]).unwrap_or_else(|| id.clone()),
                    id,
                    extractor: "Tweakers".into(),
                    webpage_url: url.to_string(),
                    description: jstr(item, &["description"]),
                    thumbnail: jstr(item, &["poster"]),
                    duration: jnum(item, &["duration"]),
                    uploader_id: jstr(item, &["account"]),
                    formats,
                    ..Default::default()
                }));
            }
        }
    }
    let (_, html) = http.get_text(&format!("https://tweakers.net/video/{id}/"), &[]).await.map_err(waf)?;
    if let Some(yt) = search(&html, &[r#"YouTubePlayer\.init\([^{]*\{[^}]*"youtubeId"\s*:\s*"([\w-]{11})""#]) {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
    }
    Err(ExtractError::unavailable("Tweakers: no video on this page"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_formats() {
        assert_eq!(video_id("https://tweakers.net/video/9926/new-nintendo-3ds-xl-op-alle-fronten-beter.html").as_deref(), Some("9926"));
        assert!(video_id("https://tweakers.net/reviews/9926/").is_none());
        let item = json!({"locations":{"progressive":[{"label":"720p","width":1280,"height":720,"sources":[{"src":"https://v/a.mp4","type":"video/mp4"}]}]}});
        let f = formats(&item);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].ext.as_str()), ("720p", Some(720), "mp4"));
        let h = r#"YouTubePlayer.init('tnet_video_9926', {"videoId":9926,"videoTitle":"N","holderImage":"x","youtubeId":"Oqem__JbCVg","width":980});"#;
        assert_eq!(search(h, &[r#"YouTubePlayer\.init\([^{]*\{[^}]*"youtubeId"\s*:\s*"([\w-]{11})""#]).as_deref(), Some("Oqem__JbCVg"));
    }
}
