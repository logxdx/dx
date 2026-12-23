//! muse.ai videos (`muse.ai/v/<id>[-<name>]`, `muse.ai/embed/<id>`): the embed page's player data (`player.setData`)
//! gives the source file, and for processed uploads the HLS and DASH renditions next to it.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, json_after, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "muse.ai" {
        return None;
    }
    match path_parts(url).as_slice() {
        [kind, id, ..] if kind == "v" || kind == "embed" => {
            let id: String = id.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            (!id.is_empty()).then_some(id)
        }
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(&format!("https://muse.ai/embed/{id}"), &[]).await.map_err(|e| match e.code {
        "HTTP_FORBIDDEN" => ExtractError::login("muse.ai: this video is private (pass --cookies from an account that can see it)"),
        "NOT_FOUND" => ExtractError::unavailable("muse.ai: no such video"),
        _ => e,
    })?;
    let data = json_after(&html, "player.setData(").ok_or_else(|| ExtractError::parse("muse.ai: no player data"))?;
    let src = jstr(&data, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("muse.ai gave no video link"))?;
    let mut source = Format::http("source", &src, &jstr(&data, &["filename"]).and_then(|f| url_ext(&format!("https://x/{f}"))).unwrap_or_else(|| "mp4".into()));
    source.width = ju64(&data, &["width"]).map(|w| w as u32);
    source.height = ju64(&data, &["height"]).map(|h| h as u32);
    source.filesize = ju64(&data, &["size"]);
    source.preference = Some(1);
    let mut formats = vec![source];
    if let Some(base) = src.strip_suffix("/data") {
        formats.push(Format::hls("hls", &format!("{base}/videos/hls.m3u8")));
        formats.push(Format::dash("dash", &format!("{base}/videos/dash.mpd")));
    }
    let ts = ju64(&data, &["tcreated"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&data, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "MuseAI".into(),
        webpage_url: format!("https://muse.ai/v/{id}"),
        duration: jnum(&data, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(&data, &["owner_name"]),
        uploader_id: jstr(&data, &["owner_username"]),
        view_count: ju64(&data, &["views"]),
        age_limit: data["mature"].as_bool().filter(|m| *m).map(|_| 18),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://muse.ai/embed/YdTWvUW").as_deref(), Some("YdTWvUW"));
        assert_eq!(video_id("https://muse.ai/v/gQ4gGAA-0756").as_deref(), Some("gQ4gGAA"));
        assert_eq!(video_id("https://muse.ai/docs"), None);
        assert_eq!(video_id("https://example.com/v/abc"), None);
    }
}
