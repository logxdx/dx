//! TBS FREE (`cu.tbs.co.jp`): episodes (`/episode/<code>`, played through STREAKS, Japan only), programmes
//! (`/program/<id>`: its episode list, else its current episode) and playlists (`/playlist/<hash>`: programmes and
//! episodes). The episode metadata comes from the page's `window.app` state.

use super::common::{cap, js_after};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;

const BASE: &str = "https://cu.tbs.co.jp";

enum Kind {
    Episode(String),
    Program(String),
    Playlist(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = cap(r"^https?://cu\.tbs\.co\.jp/episode/([\d_]+)", url, "") {
        return Some(Kind::Episode(id));
    }
    if let Some(id) = cap(r"^https?://cu\.tbs\.co\.jp/program/(\d+)", url, "") {
        return Some(Kind::Program(id));
    }
    cap(r"^https?://cu\.tbs\.co\.jp/playlist/([\da-f]+)", url, "").map(Kind::Playlist)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn app_state(http: &Http, url: &str) -> Result<Value> {
    let (_, page) = http.get_text(url, &[]).await?;
    js_after(&page, r"window\.app\s*=").ok_or_else(|| ExtractError::parse("TBS FREE: no page state"))
}

/// The first non-phonetic `value` of a localized list (`[{"locale":"ja-JP","value":"..."}]`).
fn localized(v: &Value) -> Option<String> {
    v.as_array()?.iter().filter(|x| x["is_phonetic"] != true).find_map(|x| jstr(x, &["value"]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Episode(id) => episode(http, &id).await,
        Kind::Program(id) => {
            let app = app_state(http, &format!("{BASE}/program/{id}")).await?;
            let p = &app["falcorCache"]["catalog"]["program"][&id]["false"]["value"];
            let mut codes: Vec<String> =
                p["custom_data"]["seriesList"]["episodeCode"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect();
            if codes.is_empty() {
                // The page only carries the programme's current episode.
                codes.extend(jstr(&app, &["falcorCache", "catalog", "episode", &id, "value", "custom_data", "ref_id"]));
            }
            if codes.is_empty() {
                return Err(ExtractError::unavailable("TBS FREE: this programme has no episode online"));
            }
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(p, &["custom_data", "program_name"]).or_else(|| localized(&p["title"])).unwrap_or_else(|| id.clone()),
                extractor: "tbsjp:program".into(),
                webpage_url: format!("{BASE}/program/{id}"),
                entries: codes.into_iter().map(|c| Entry { url: format!("{BASE}/episode/{c}"), id: Some(c), ..Default::default() }).collect(),
                ..Default::default()
            }))
        }
        Kind::Playlist(id) => {
            let app = app_state(http, &format!("{BASE}/playlist/{id}")).await?;
            let pl = &app["falcorCache"]["playList"][&id];
            let entries = pl["catalogs"]["value"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    let cid = jstr(c, &["content_id"])?;
                    let url = match jstr(c, &["content_type"]).as_deref() {
                        Some("tv_show") => format!("{BASE}/program/{cid}"),
                        Some("tv_episode") => format!("{BASE}/episode/{cid}"),
                        _ => return None,
                    };
                    Some(Entry { url, id: Some(cid), title: localized(&c["title"]), ..Default::default() })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(pl, &["display_name", "value"]).unwrap_or_else(|| id.clone()),
                extractor: "tbsjp:playlist".into(),
                webpage_url: format!("{BASE}/playlist/{id}"),
                entries,
                ..Default::default()
            }))
        }
    }
}

async fn episode(http: &Http, id: &str) -> Result<Extracted> {
    let page = format!("{BASE}/episode/{id}");
    let app = app_state(http, &page).await.unwrap_or_default();
    let ep = &app["falcorCache"]["catalog"]["episode"][id]["value"];
    let mut m = streaks(http, "tbs", &format!("ref:{id}"), &[("Origin", BASE)]).await?;
    m.extractor = "tbsjp".into();
    m.webpage_url = page;
    if let Some(t) = localized(&ep["title"]) {
        let show = localized(&ep["tv_episode_info"]["parent_show_title"]).or_else(|| jstr(ep, &["custom_data", "program_name"]));
        m.title = match show {
            Some(s) if !t.contains(&s) => format!("{s} {t}"),
            _ => t,
        };
    }
    m.description = localized(&ep["description"]).or(m.description);
    m.duration = jnum(ep, &["tv_episode_info", "duration"]).or(m.duration);
    m.uploader = ep["tv_show_info"]["networks"].as_array().and_then(|n| n.first()).and_then(|n| n.as_str()).map(str::to_string);
    if let Some(ts) = jstr(ep, &["created_at"]).and_then(|t| unix_from_iso(&t)) {
        m.timestamp = Some(ts);
        m.upload_date = Some(date_from_unix(ts));
    }
    if m.thumbnail.is_none() {
        m.thumbnail = jstr(ep, &["artwork", "0", "url"]);
    }
    Ok(Extracted::Video(m))
}

/// A STREAKS media (`project`, `media` an id or `ref:<reference>`) through the playback API: its HLS streams and
/// subtitles. DRM-only media answers DRM_PROTECTED, a country refusal GEO_BLOCKED.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert!(matches!(kind("https://cu.tbs.co.jp/episode/14694_2094162_1000123656"), Some(Kind::Episode(i)) if i == "14694_2094162_1000123656"));
        assert!(matches!(kind("https://cu.tbs.co.jp/program/14694"), Some(Kind::Program(i)) if i == "14694"));
        assert!(matches!(kind("https://cu.tbs.co.jp/playlist/184f9970e7ba48e4915f1b252c55015e"), Some(Kind::Playlist(_))));
        assert!(kind("https://www.tbs.co.jp/anime/").is_none());
    }

    #[test]
    fn localized_skips_phonetic() {
        let v: Value = serde_json::json!([{"is_phonetic": true, "value": "カナ"}, {"locale": "ja-JP", "value": "漢字"}]);
        assert_eq!(localized(&v).as_deref(), Some("漢字"));
    }
}
