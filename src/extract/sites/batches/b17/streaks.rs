//! The STREAKS playback API (copied from batch 08's TBS FREE helper, which other slots can't reach): a media's HLS
//! streams and subtitles. DRM-only media answers DRM_PROTECTED, a country refusal GEO_BLOCKED.

use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Format, Http, Media, Result, Subtitle};

/// A STREAKS media (`project`, `media` an id or `ref:<reference>`) through the playback API.
pub async fn streaks(http: &Http, project: &str, media: &str, headers: &[(&str, &str)]) -> Result<Media> {
    let api = format!("https://playback.api.streaks.jp/v1/projects/{project}/medias/{media}");
    let mut h = vec![("Accept", "application/json"), ("Origin", "https://players.streaks.jp")];
    for (k, v) in headers {
        h.retain(|(hk, _)| !hk.eq_ignore_ascii_case(k));
        h.push((k, v));
    }
    let (status, r) = http.get_json_status(&api, &h).await?;
    if status >= 400 {
        let code = jstr(&r, &["code"]).unwrap_or_default();
        let msg = jstr(&r, &["message"]).unwrap_or_default();
        return Err(match (code.as_str(), crate::extract::util::ju64(&r, &["id"])) {
            ("GEO_RESTRICTED", _) | ("REQUEST_FAILED", Some(124)) => {
                ExtractError::new("GEO_BLOCKED", "STREAKS: this video is only available in Japan")
            }
            ("NOT_FOUND", _) | ("MEDIA_NOT_FOUND", _) => ExtractError::unavailable(format!("STREAKS: media not found (expired?) {msg}")),
            _ => ExtractError::new("HTTP_STATUS", format!("STREAKS answered {status}: {code} {msg}")),
        });
    }
    let live = matches!(jstr(&r, &["type"]).as_deref(), Some("linear" | "live"));
    let mut formats = Vec::new();
    let mut drm = false;
    for s in r["sources"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if s["key_systems"].as_object().is_some_and(|k| !k.is_empty()) {
            drm = true;
            continue;
        }
        let ty = jstr(s, &["type"]).unwrap_or_default();
        if ty.contains("mpegurl") || src.contains(".m3u8") {
            formats.push(Format::hls("hls", &src));
        }
    }
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("STREAKS") } else { ExtractError::unavailable("STREAKS gave no stream") });
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for t in r["tracks"].as_array().into_iter().flatten() {
        let kind = jstr(t, &["kind"]).unwrap_or_default();
        let Some(src) = jstr(t, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if kind == "captions" || kind == "subtitles" {
            let lang = jstr(t, &["srclang"]).map(|l| l.to_lowercase()).unwrap_or_else(|| "ja".into());
            let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "vtt".into());
            subtitles.entry(lang).or_insert_with(Vec::new).push(Subtitle { url: src, ext, name: None });
        }
    }
    let ts = jstr(&r, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let id = jstr(&r, &["id"]).unwrap_or_else(|| media.to_string());
    Ok(Media {
        title: jstr(&r, &["name"]).unwrap_or_else(|| id.clone()),
        id,
        uploader_id: Some(project.to_string()),
        description: jstr(&r, &["description"]),
        duration: jnum(&r, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&r, &["thumbnail", "src"]).or_else(|| jstr(&r, &["poster", "src"])),
        tags: r["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        is_live: Some(live),
        formats,
        subtitles,
        ..Default::default()
    })
}
