//! The Chosen (`watch.thechosen.tv/video/<id>`, `/watch/<id>`): the site's video API names the HLS (or DASH) master
//! playlist, which carries the many audio and subtitle languages, and the episode's metadata.

use super::common::re;
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?watch\.thechosen\.tv/(?:video|watch)/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let meta = http.get_json(&format!("https://api.watch.thechosen.tv/v1/videos/{id}"), &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("The Chosen: video not found")
        } else {
            e
        }
    })?;
    let mut formats = Vec::new();
    for (i, v) in meta["details"]["video"].as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(v, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if u.contains(".m3u8") {
            formats.push(Format::hls(&format!("hls-{i}"), &u));
        } else if u.contains(".mpd") {
            formats.push(Format::dash(&format!("dash-{i}"), &u));
        }
    }
    if formats.is_empty() {
        let why = if meta["isLocked"].as_bool() == Some(true) { "this video is locked" } else { "no stream for this video" };
        return Err(ExtractError::unavailable(format!("The Chosen: {why}")));
    }
    let thumbnails: Vec<Thumbnail> = ["thumbs", "thumbnails"]
        .iter()
        .filter_map(|k| meta[*k].as_object())
        .flat_map(|o| o.values())
        .filter_map(|v| v.as_str().filter(|u| u.starts_with("http")))
        .map(|u| Thumbnail { url: u.to_string(), width: None, height: None })
        .collect();
    Ok(Extracted::Video(Media {
        title: jstr(&meta, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "TheChosen".into(),
        webpage_url: url.to_string(),
        description: jstr(&meta, &["description"]),
        duration: jnum(&meta, &["duration"]).filter(|d| *d > 0.0),
        thumbnail: thumbnails.first().map(|t| t.url.clone()).or_else(|| jstr(&meta, &["thumbnail"])),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://watch.thechosen.tv/video/184683594325").as_deref(), Some("184683594325"));
        assert_eq!(video_id("https://watch.thechosen.tv/video/cms2998xu0094272m1s0pev2t").as_deref(), Some("cms2998xu0094272m1s0pev2t"));
        assert_eq!(video_id("https://watch.thechosen.tv/watch/184683594325").as_deref(), Some("184683594325"));
        assert!(!matches("https://watch.thechosen.tv/group/309237658592"));
    }
}
