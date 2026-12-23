//! STREAKS, the Japanese video platform (`players.streaks.jp/<project>/<api key>/index.html?m=<media>` player links
//! and `playback.api.streaks.jp/v1/projects/<project>/medias/<media>` API links; `<media>` an id or `ref:<reference>`).
//! The playback API (with the player's API key) gives the HLS sources, subtitles and metadata; a live source with
//! server-side ads first gets its session parameters. Completed from the STREAKS helpers of batches 08 and 17.
//! DRM-only media answers DRM_PROTECTED, a playback refusal from outside Japan GEO_BLOCKED.

use super::common::{post_json_status, re};
use crate::extract::util::{date_from_unix, jnum, jstr, query_param, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// (project, media, API key).
fn parts(url: &str) -> Option<(String, String, Option<String>)> {
    static PLAYER: OnceLock<regex::Regex> = OnceLock::new();
    static API: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&PLAYER, r"^https?://players\.streaks\.jp/([\w-]+)/([\da-f]+)/index\.html\?").captures(url) {
        let m = query_param(url, "m").filter(|m| {
            let id = m.strip_prefix("ref:").unwrap_or(m);
            !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })?;
        return Some((c[1].to_string(), m, Some(c[2].to_string())));
    }
    let c = re(&API, r"^https?://playback\.api\.streaks\.jp/v1/projects/([\w-]+)/medias/((?:ref:)?[\w-]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), None))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn api_error(status: u16, r: &Value) -> ExtractError {
    let code = jstr(r, &["code"]).unwrap_or_default();
    let msg = jstr(r, &["message"]).unwrap_or_default();
    let id = jnum(r, &["id"]).map(|n| n as i64);
    match (code.as_str(), id) {
        ("GEO_RESTRICTED", _) | ("REQUEST_FAILED", Some(124)) | ("PLAYBACK_FORBIDDEN", _) => {
            ExtractError::new("GEO_BLOCKED", format!("STREAKS refused playback ({code}: {msg}); its media mostly play only in Japan"))
        }
        ("REQUEST_FAILED", Some(126)) => ExtractError::new("HTTP_FORBIDDEN", "STREAKS: access denied (invalid or missing API key; use the player link)"),
        ("MEDIA_NOT_FOUND", _) | ("NOT_FOUND", _) => ExtractError::unavailable(format!("STREAKS: media not found ({msg})")),
        _ => ExtractError::new("HTTP_STATUS", format!("STREAKS answered {status}: {code} {msg}")),
    }
}

/// The media's metadata and the HLS sources that aren't DRM-only: (media, sources needing an SSAI session).
fn parse(r: &Value, project: &str, media: &str, url: &str) -> Result<(Media, Vec<(usize, String)>)> {
    let live_status = jstr(r, &["type"]);
    let live = matches!(live_status.as_deref(), Some("linear" | "live"));
    let mut formats = Vec::new();
    let mut ssai = Vec::new();
    let mut drm = false;
    let has_ssai = r["sources"].as_array().into_iter().flatten().any(|s| s["ssai"].is_object());
    for s in r["sources"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if s["key_systems"].as_object().is_some_and(|k| !k.is_empty()) {
            drm = true;
            continue;
        }
        let ty = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
        if !(ty.contains("mpegurl") || url_ext(&src).as_deref() == Some("m3u8")) {
            continue;
        }
        if live && has_ssai {
            if let Some(sid) = jstr(s, &["id"]) {
                ssai.push((formats.len(), sid));
            }
        }
        formats.push(Format::hls(&format!("hls-{}", formats.len()), &src));
    }
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("STREAKS") } else { ExtractError::unavailable("STREAKS gave no HLS stream") });
    }
    if formats.len() == 1 {
        formats[0].format_id = "hls".into();
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in r["tracks"].as_array().into_iter().flatten() {
        let kind = jstr(t, &["kind"]).unwrap_or_default();
        let Some(src) = jstr(t, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if kind == "captions" || kind == "subtitles" {
            let lang = jstr(t, &["srclang"]).map(|l| l.to_lowercase()).unwrap_or_else(|| "ja".into());
            let ext = url_ext(&src).unwrap_or_else(|| "vtt".into());
            subtitles.entry(lang).or_default().push(Subtitle { url: src, ext, name: jstr(t, &["label"]) });
        }
    }
    let ts = jstr(r, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let id = jstr(r, &["id"]).unwrap_or_else(|| media.to_string());
    let m = Media {
        title: jstr(r, &["name"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Streaks".into(),
        webpage_url: url.to_string(),
        uploader_id: Some(project.to_string()),
        description: jstr(r, &["description"]),
        duration: jnum(r, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(r, &["thumbnail", "src"]).or_else(|| jstr(r, &["poster", "src"])),
        tags: r["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).filter(|t| !t.is_empty()).collect(),
        is_live: Some(live),
        formats,
        subtitles,
        ..Default::default()
    };
    Ok((m, ssai))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (project, media, key) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://playback.api.streaks.jp/v1/projects/{project}/medias/{media}");
    let mut h: Vec<(&str, &str)> = vec![("Accept", "application/json"), ("Origin", "https://players.streaks.jp"), ("Referer", "https://players.streaks.jp/")];
    if let Some(k) = key.as_deref() {
        h.push(("X-Streaks-Api-Key", k));
    }
    let (status, r) = http.get_json_status(&api, &h).await?;
    if status >= 400 {
        return Err(api_error(status, &r));
    }
    let (mut m, ssai) = parse(&r, &project, &media, url)?;
    // Live sources with server-side ads: the session's query goes on the manifest link.
    for (i, source_id) in ssai {
        let sess = format!("https://ssai.api.streaks.jp/v1/projects/{project}/medias/{}/ssai/session", m.id);
        if let Ok((s, v)) = post_json_status(http, &sess, &json!({ "id": source_id }), &[("Accept", "application/json")]).await {
            if let Some(q) = (s < 400).then(|| jstr(&v, &["0", "query"])).flatten() {
                let f = &mut m.formats[i];
                f.url = format!("{}{}{}", f.url, if f.url.contains('?') { '&' } else { '?' }, q.trim_start_matches('?'));
            }
        }
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            parts("https://players.streaks.jp/tipness/08155cd19dc14c12bebefb69b92eafcc/index.html?m=ba2c253508914d9ea061a5f26bc58b20"),
            Some(("tipness".into(), "ba2c253508914d9ea061a5f26bc58b20".into(), Some("08155cd19dc14c12bebefb69b92eafcc".into())))
        );
        assert_eq!(
            parts("https://players.streaks.jp/ktv-web/0298e8964c164ab384c07ef6e08c444b/index.html?m=ref:mycoffeetime_250317").map(|p| p.1),
            Some("ref:mycoffeetime_250317".into())
        );
        assert_eq!(
            parts("https://playback.api.streaks.jp/v1/projects/tver-olympic/medias/ref:sp_240806_1748_dvr"),
            Some(("tver-olympic".into(), "ref:sp_240806_1748_dvr".into(), None))
        );
        assert!(parts("https://players.streaks.jp/x/abc/index.html?a=1").is_none());
    }

    #[test]
    fn api() {
        let r = json!({"id": "dccd", "name": "わたしの珈琲時間_250317", "type": "file", "created_at": "2025-03-17T00:00:00Z",
            "sources": [{"src": "https://x/drm.m3u8", "type": "application/x-mpegURL", "key_systems": {"com.widevine.alpha": {}}},
                        {"src": "https://x/a.m3u8", "type": "application/x-mpegURL"}],
            "tracks": [{"kind": "subtitles", "src": "https://x/ja.vtt", "srclang": "JA"}]});
        let (m, ssai) = parse(&r, "ktv-web", "ref:x", "https://u").unwrap();
        assert_eq!((m.id.as_str(), m.formats.len(), m.is_live), ("dccd", 1, Some(false)));
        assert!(ssai.is_empty());
        assert_eq!(m.subtitles["ja"][0].url, "https://x/ja.vtt");
        let only_drm = json!({"sources": [{"src": "https://x/drm.m3u8", "type": "application/x-mpegURL", "key_systems": {"a": {}}}]});
        assert_eq!(parse(&only_drm, "p", "m", "https://u").unwrap_err().code, "DRM_PROTECTED");
        let live = json!({"id": "c4", "type": "linear", "sources": [{"id": "s1", "src": "https://x/l.m3u8", "type": "application/x-mpegURL", "ssai": {}}]});
        let (_, ssai) = parse(&live, "tbs", "ref:simul-02", "https://u").unwrap();
        assert_eq!(ssai, vec![(0, "s1".to_string())]);
        assert_eq!(api_error(403, &json!({"code": "PLAYBACK_FORBIDDEN", "id": 141})).code, "GEO_BLOCKED");
        assert_eq!(api_error(404, &json!({"code": "NOT_FOUND", "reason": "MEDIA_NOT_FOUND"})).code, "VIDEO_UNAVAILABLE");
    }
}
