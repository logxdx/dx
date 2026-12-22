//! NHK World-Japan on demand (`www3.nhk.or.jp/nhkworld/<lang>/shows/<id>/`, the older `/ondemand/video/<id>/`, and
//! radio episodes `/shows/audio/<id>/`), through the shows API the site uses: the episode's HLS playlist and its
//! metadata. Episodes are online for a limited time.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso, url_join};
use crate::extract::{hls, ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;

/// (language, is video, episode id).
fn ids(url: &str) -> Option<(String, bool, String)> {
    if host(url) != "www3.nhk.or.jp" {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("nhkworld") {
        return None;
    }
    let lang = p.get(1).filter(|l| l.len() == 2)?.clone();
    let rest: Vec<&str> = p[2..].iter().map(String::as_str).collect();
    let video_id = Regex::new(r"^\d{4}[\da-z]\d+$").ok()?;
    let audio_id = Regex::new(r"^.+-\d{8}-[\da-z]+$").ok()?;
    match rest.as_slice() {
        ["shows", id] | ["shows", "video", id] | ["ondemand", "video", id] if video_id.is_match(id) => Some((lang, true, id.to_string())),
        ["shows" | "ondemand", "audio", id] if audio_id.is_match(id) => Some((lang, false, id.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn api_url(lang: &str, video: bool, id: &str) -> String {
    let format = if video { "video" } else { "audio" };
    let kind = if id.starts_with("9999") { "clips" } else { "episodes" };
    format!("https://api.nhkworld.jp/showsapi/v1/{lang}/{format}_{kind}/{id}")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (lang, video, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let ep: Value = http.get_json(&api_url(&lang, video, &id), &[]).await?;
    let stream = if ep["video"].is_object() { &ep["video"] } else { &ep["audio"] };
    let src = jstr(stream, &["url"]).ok_or_else(|| ExtractError::unavailable("NHK World: stream not found; the episode has most likely expired"))?;
    let mut subtitles = Default::default();
    let format = if video {
        subtitles = hls::subtitles(http, &src, &[]).await;
        Format::hls("hls", &src)
    } else {
        // As the site's radio player: `<path>.m4a` is served as `vod-stream.nhk.jp/<path>/index.m3u8`.
        let path = src.strip_suffix(".m4a").unwrap_or(&src);
        let mut f = Format::hls("hls", &format!("{}/index.m3u8", url_join("https://vod-stream.nhk.jp", path))).audio_only("mp4a");
        f.ext = "m4a".into();
        f.language = Some(lang.clone());
        f
    };
    let series = jstr(&ep, &["video_program", "title"]).or_else(|| jstr(&ep, &["audio_program", "title"]));
    let title = match (&series, jstr(&ep, &["title"])) {
        (Some(s), Some(t)) => format!("{s} - {t}"),
        (s, t) => t.or(s.clone()).unwrap_or(id.clone()),
    };
    let ts = jstr(stream, &["published_at"]).or_else(|| jstr(&ep, &["first_broadcasted_at"])).and_then(|s| unix_from_iso(&s));
    let thumbnails: Vec<Thumbnail> = ep["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some(Thumbnail {
                url: url_join("https://www3.nhk.or.jp/", &jstr(i, &["url"])?),
                width: jnum(i, &["width"]).map(|w| w as u32),
                height: jnum(i, &["height"]).map(|h| h as u32),
            })
        })
        .collect();
    let lang_id = jstr(&ep, &["lang"]).unwrap_or(lang);
    Ok(Extracted::Video(Media {
        id: format!("{}-{lang_id}", jstr(&ep, &["id"]).unwrap_or(id.clone())),
        title,
        extractor: "nhkworld".into(),
        webpage_url: jstr(&ep, &["url"]).map(|u| url_join("https://www3.nhk.or.jp/", &u)).unwrap_or_else(|| url.to_string()),
        description: jstr(&ep, &["description"]),
        channel: series,
        duration: jnum(stream, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: ep["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats: vec![format],
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_api() {
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/shows/5101017/"), Some(("en".into(), true, "5101017".into())));
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/ondemand/video/2049126/"), Some(("en".into(), true, "2049126".into())));
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/shows/audio/livinginjapan-20240901-1/"), Some(("en".into(), false, "livinginjapan-20240901-1".into())));
        assert_eq!(ids("https://www3.nhk.or.jp/nhkworld/en/shows/journeys/"), None);
        assert_eq!(api_url("en", true, "9999011"), "https://api.nhkworld.jp/showsapi/v1/en/video_clips/9999011");
    }
}
