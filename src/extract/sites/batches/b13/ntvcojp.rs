//! NTV's free catch-up service (日テレ無料TADA!, `cu.ntv.co.jp/<episode>/`): the page's `window.app` state names the
//! episode's STREAKS media, played through the STREAKS playback API (HLS) with the web player's API key. Japan only:
//! elsewhere the site and the API answer GEO_BLOCKED. DRM-only media answers DRM_PROTECTED.

use super::common::{cap, js_after};
use crate::extract::util::{date_from_unix, jnum, jstr, ju64, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;

const API_KEY: &str = "df497719056b44059a0483b8faad1f4a";
const PROJECT: &str = "ntv-tada";

fn display_id(url: &str) -> Option<String> {
    let id = cap(r"^https?://cu\.ntv\.co\.jp/([\w-]+)/?(?:[?#]|$)", url, "")?;
    (!id.starts_with("program-list") && !id.starts_with("search")).then_some(id)
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The first non-phonetic `value` of a list of `{value, is_phonetic}` (NTV's titles carry their reading too).
fn non_phonetic(v: &Value) -> Option<String> {
    v.as_array()?.iter().find(|x| x["is_phonetic"].as_bool() == Some(false)).and_then(|x| jstr(x, &["value"]))
}

/// A STREAKS media through the playback API: its HLS streams and subtitles.
async fn streaks(http: &Http, project: &str, media: &str, api_key: &str) -> Result<Media> {
    let api = format!("https://playback.api.streaks.jp/v1/projects/{project}/medias/{media}");
    let h = [("Accept", "application/json"), ("Origin", "https://players.streaks.jp"), ("X-Streaks-Api-Key", api_key)];
    let (status, r) = http.get_json_status(&api, &h).await?;
    if status >= 400 {
        let code = jstr(&r, &["code"]).unwrap_or_default();
        let msg = jstr(&r, &["message"]).unwrap_or_default();
        return Err(match (code.as_str(), ju64(&r, &["id"])) {
            ("REQUEST_FAILED", Some(124)) | ("GEO_RESTRICTED", _) => ExtractError::new("GEO_BLOCKED", "STREAKS: this video is only available in Japan"),
            ("REQUEST_FAILED", Some(126)) => ExtractError::new("HTTP_FORBIDDEN", "STREAKS: access denied (invalid or missing API key)"),
            ("MEDIA_NOT_FOUND", _) => ExtractError::unavailable(format!("STREAKS: {code}: {msg}")),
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
        if (ty.contains("mpegurl") || src.contains(".m3u8")) && !formats.iter().any(|f: &Format| f.url == src) {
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
            let ext = url_ext(&src).unwrap_or_else(|| "vtt".into());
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

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        // CloudFront refuses requests from outside Japan.
        "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", format!("NTV TADA! answers from Japan only ({})", e.message)),
        _ => e,
    })?;
    let app = js_after(&page, r"window\.app\s*=\s*").ok_or_else(|| ExtractError::parse("NTV: no window.app state in the page"))?;
    let info = &app["falcorCache"]["catalog"]["episode"][&id]["value"];
    let media_id = jstr(info, &["streaks_data", "mediaid"])
        .or_else(|| jnum(info, &["streaks_data", "mediaid"]).map(|n| (n as u64).to_string()))
        .ok_or_else(|| ExtractError::unavailable("NTV: no STREAKS media for this episode"))?;
    let mut m = streaks(http, PROJECT, &media_id, API_KEY).await?;
    let ep = &info["tv_episode_info"];
    let custom = &info["custom_data"];
    if let Some(t) = non_phonetic(&info["title"]) {
        m.title = t;
    }
    m.id = jstr(info, &["content_id"]).or_else(|| jnum(info, &["content_id"]).map(|n| (n as u64).to_string())).unwrap_or(m.id);
    m.extractor = "cu.ntv.co.jp".into();
    m.webpage_url = format!("https://cu.ntv.co.jp/{id}/");
    m.description = jstr(custom, &["program_detail"]).or(m.description);
    m.duration = jnum(ep, &["duration"]).or(m.duration);
    m.uploader = jstr(custom, &["network_name"]);
    m.uploader_id = jstr(custom, &["network_id"]).or(m.uploader_id);
    m.age_limit = info["is_adult_only_content"].as_bool().filter(|a| *a).map(|_| 18);
    let tags: Vec<String> = info["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
    if !tags.is_empty() {
        m.tags = tags;
    }
    m.thumbnail = info["artwork"].as_array().into_iter().flatten().find_map(|a| jstr(a, &["url"])).or(m.thumbnail);
    m.channel = non_phonetic(&ep["parent_show_title"]);
    m.channel_id = jstr(ep, &["show_content_id"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_titles() {
        assert_eq!(display_id("https://cu.ntv.co.jp/gaki_20250525/").as_deref(), Some("gaki_20250525"));
        assert_eq!(display_id("https://cu.ntv.co.jp/gaki_20250525").as_deref(), Some("gaki_20250525"));
        assert!(display_id("https://cu.ntv.co.jp/program-list/").is_none());
        assert!(display_id("https://cu.ntv.co.jp/search/").is_none());
        assert!(display_id("https://cu.ntv.co.jp/a/b").is_none());
        assert_eq!(
            non_phonetic(&json!([{"value": "がき", "is_phonetic": true}, {"value": "ガキ使", "is_phonetic": false}])).as_deref(),
            Some("ガキ使")
        );
    }
}
