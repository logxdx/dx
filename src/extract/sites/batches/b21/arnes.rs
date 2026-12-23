//! Arnes Video (Slovenian academic network): a video (`video.arnes.si/[<lang>/]watch|embed/<id>`,
//! `video.arnes.si/api/asset/<id>/...`) through its public API.

use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

const BASE: &str = "https://video.arnes.si";

fn video_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://video\.arnes\.si/(?:[a-z]{2}/)?(?:watch|embed|api/(?:asset|public/video))/([0-9a-zA-Z]{12})")
        .ok()?
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("{BASE}/api/public/video/{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Arnes Video: no such video"),
        "HTTP_FORBIDDEN" => ExtractError::login("Arnes Video: this video is private (use --cookies from a signed-in browser)"),
        _ => e,
    })?;
    let v = &d["data"];
    let mut formats = Vec::new();
    for m in v["media"].as_array().into_iter().flatten() {
        let Some(u) = jstr(m, &["url"]) else { continue };
        let fid = jstr(m, &["format"]).map(|f| f.trim_start_matches("FORMAT_").to_string()).unwrap_or_else(|| "http".into());
        let mut f = Format::http(&fid, &format!("{BASE}{u}"), "mp4");
        f.format_note = jstr(m, &["formatTranslation"]);
        f.width = jnum(m, &["width"]).map(|n| n as u32);
        f.height = jnum(m, &["height"]).map(|n| n as u32);
        if fid.contains("AUDIO") || fid.contains("MP3") {
            f.ext = "mp3".into();
            f = f.audio_only("mp3");
        }
        formats.push(f);
    }
    super::common::unique_ids(&mut formats);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Arnes Video: no files for this video"));
    }
    let ts = jstr(v, &["creationTime"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "video.arnes.si".into(),
        webpage_url: url.into(),
        description: jstr(v, &["description"]),
        uploader: jstr(v, &["author"]),
        channel: jstr(v, &["channel", "name"]),
        channel_id: jstr(v, &["channel", "url"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(v, &["duration"]).map(|d| d / 1000.0),
        view_count: jnum(v, &["views"]).map(|n| n as u64),
        thumbnail: jstr(v, &["thumbnailUrl"]).map(|t| format!("{BASE}{t}")),
        tags: v["hashtags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://video.arnes.si/watch/a1qrWTOQfVoU?t=10").as_deref(), Some("a1qrWTOQfVoU"));
        assert_eq!(video_id("https://video.arnes.si/api/asset/s1YjnV7hadlC/play.mp4").as_deref(), Some("s1YjnV7hadlC"));
        assert_eq!(video_id("https://video.arnes.si/embed/s1YjnV7hadlC").as_deref(), Some("s1YjnV7hadlC"));
        assert_eq!(video_id("https://video.arnes.si/en/watch/s1YjnV7hadlC").as_deref(), Some("s1YjnV7hadlC"));
        assert!(!matches("https://video.arnes.si/watch/short"));
    }
}
