//! Fuyin TV episodes (`www.fuyin.tv/html/<series>/<id>.html`): the site's movie-URL API names the episode and its
//! (signed) stream link; the page's description meta adds the description.

use super::common::re;
use crate::extract::util::{jstr, meta, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?fuyin\.tv/html/\d+/(\d+)\.html").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn format(link: &str) -> Format {
    if url_ext(link).as_deref() == Some("m3u8") {
        Format::hls("hls", link)
    } else {
        Format::http("http", link, "mp4")
    }
}

fn media(id: String, d: &Value, description: Option<String>, url: &str) -> Result<Media> {
    let link = jstr(d, &["data", "url"]).filter(|u| u.starts_with("http")).ok_or_else(|| {
        ExtractError::unavailable(format!("Fuyin TV: {}", jstr(d, &["msg"]).unwrap_or_else(|| "no stream for this episode".into())))
    })?;
    Ok(Media {
        title: jstr(d, &["data", "title"]).unwrap_or_else(|| id.clone()),
        extractor: "FuyinTV".into(),
        webpage_url: url.to_string(),
        description,
        playlist: jstr(d, &["data", "movie_title"]),
        formats: vec![format(&link)],
        id,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://www.fuyin.tv/api/api/tv.movie/url?urlid={id}"), &[("Referer", url)]).await?;
    let description = http.get_text(url, &[]).await.ok().and_then(|(_, html)| meta(&html, &["description"]));
    Ok(Extracted::Video(media(id, &d, description, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parse() {
        assert_eq!(video_id("https://www.fuyin.tv/html/2733/44129.html").as_deref(), Some("44129"));
        assert!(!matches("https://www.fuyin.tv/html/2733.html"));
        let d = json!({"code": 1, "data": {"title": "第1集", "movie_title": "光照中华", "url": "https://v.example/a.mp4/index.m3u8?auth_key=1"}});
        let m = media("44129".into(), &d, None, "u").unwrap();
        assert_eq!(m.title, "第1集");
        assert_eq!(m.formats[0].protocol, crate::extract::Protocol::M3u8);
        assert!(media("1".into(), &json!({"code": 0, "msg": "gone"}), None, "u").is_err());
    }
}
