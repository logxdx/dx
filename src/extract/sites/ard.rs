//! ARD Mediathek (`ardmediathek.de/video/.../<id>`, `/player/<id>`, `/live/<id>`), through the page gateway the
//! site's player reads: the MP4 renditions and HLS ladder of every stream (main, sign language; standard audio,
//! audio description, clear speech) and the subtitles. Most films play only in Germany, Austria and Switzerland:
//! those answer GEO_BLOCKED from elsewhere.
//!
//! Also the Mediathek's collections (`/sendung/...`, `/serie/.../<id>/<season>[/OV|AD]`, `/sammlung/...`) as
//! playlists, and the ARD Audiothek (`ardaudiothek.de` / `ardsounds.de`): single episodes and whole shows through
//! the Audiothek's GraphQL API (audio isn't geo-limited).

use crate::extract::util::{abs_url, date_from_unix, host, jnum, jstr, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    item_id(url).is_some() || collection(url).is_some() || audiothek(url).is_some()
}

/// A Mediathek collection link: (kind `sendung`/`serie`/`sammlung`, id, season, version `OV`/`AD`).
fn collection(url: &str) -> Option<(String, String, Option<String>, Option<String>)> {
    if !matches!(host(url).as_str(), "ardmediathek.de" | "beta.ardmediathek.de") {
        return None;
    }
    let p = path_parts(url);
    let k = p.iter().position(|s| matches!(s.as_str(), "sendung" | "serie" | "sammlung"))?;
    if k > 1 {
        return None;
    }
    let mut rest: Vec<&str> = p[k + 1..].iter().map(String::as_str).collect();
    let mut version = None;
    let mut season = None;
    if rest.len() >= 2 && matches!(rest.last(), Some(&("OV" | "AD"))) {
        version = rest.pop().map(str::to_string);
    }
    if rest.len() >= 2 && rest.last().is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())) {
        season = rest.pop().map(str::to_string);
    } else if version.is_some() {
        return None;
    }
    let id = rest.last()?;
    // Collections (`sammlung`) are named by a slug nowadays (`/sammlung/schule-ohne-smartphone`).
    let slug_ok = p[k] == "sammlung" && rest.len() == 1 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    (!id.is_empty() && (slug_ok || id.chars().all(|c| c.is_ascii_alphanumeric()))).then(|| (p[k].clone(), id.to_string(), season, version))
}

/// An Audiothek link: (is a show, urn).
fn audiothek(url: &str) -> Option<(bool, String)> {
    if !matches!(host(url).as_str(), "ardaudiothek.de" | "ardsounds.de") {
        return None;
    }
    let p = path_parts(url);
    let show = match p.first().map(String::as_str) {
        Some("episode") => false,
        Some("sendung") => true,
        _ => return None,
    };
    let urn = p.iter().skip(1).find(|s| s.starts_with("urn:ard:"))?;
    let parts: Vec<&str> = urn.split(':').collect();
    let [_, _, kind, hex] = parts.as_slice() else { return None };
    let kind_ok = if show { *kind == "show" } else { matches!(*kind, "episode" | "section" | "extra") };
    (kind_ok && hex.len() == 16 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| (show, urn.clone()))
}

fn item_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "ardmediathek.de" | "beta.ardmediathek.de") {
        return None;
    }
    let p = path_parts(url);
    // `/video/...`, `/player/...`, `/live/...`, optionally after a channel segment (`/ard/video/...`).
    let k = p.iter().position(|s| matches!(s.as_str(), "video" | "player" | "live"))?;
    if k > 1 || p.len() < k + 2 {
        return None;
    }
    let id = p.last()?;
    (id.len() >= 6 && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.clone())
}

/// Every stream's renditions as formats; the main picture with the broadcast sound ranks first. `media` is an ARD
/// player media collection (also embedded as `mc` in the player config of the ARD stations' own sites).
pub(crate) fn formats_from(media: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for stream in media["streams"].as_array().into_iter().flatten() {
        let kind = jstr(stream, &["kind"]).unwrap_or_else(|| "main".into());
        for m in stream["media"].as_array().into_iter().flatten() {
            let Some(u) = jstr(m, &["url"]).filter(|u| u.starts_with("http")) else { continue };
            let audio_kind = jstr(m, &["audios", "0", "kind"]).unwrap_or_else(|| "standard".into());
            let lang = jstr(m, &["audios", "0", "languageCode"]).unwrap_or_else(|| "deu".into());
            let pref = if kind == "main" { 0 } else { -10 } + if audio_kind == "standard" { 0 } else { -5 };
            let tag = if audio_kind == "standard" { kind.clone() } else { format!("{kind}-{audio_kind}") };
            let is_hls = url_ext(&u).as_deref() == Some("m3u8") || jstr(m, &["mimeType"]).is_some_and(|t| t.contains("mpegurl"));
            let audio_only = jstr(m, &["mimeType"]).is_some_and(|t| t.starts_with("audio/")) || stream["isAudioOnly"].as_bool() == Some(true);
            let mut f = if is_hls {
                let f = Format::hls(&format!("hls-{tag}"), &u);
                if audio_only {
                    f.audio_only("aac")
                } else {
                    f
                }
            } else if audio_only {
                let ext = url_ext(&u).unwrap_or_else(|| "mp3".into());
                let n = out.iter().filter(|f| f.format_id.starts_with(&format!("http-{tag}"))).count();
                let id = if n == 0 { format!("http-{tag}") } else { format!("http-{tag}-{n}") };
                let acodec = if ext == "mp3" { "mp3" } else { "aac" };
                Format::http(&id, &u, &ext).audio_only(acodec)
            } else {
                let width = jnum(m, &["maxHResolutionPx"]).map(|w| w as u32);
                // The stations' own players give only the width: their files are 16:9.
                let height = jnum(m, &["maxVResolutionPx"]).map(|h| h as u32).or_else(|| width.map(|w| (w as f64 * 9.0 / 16.0).round() as u32));
                let mut f = Format::http(&format!("http-{tag}-{}p", height.unwrap_or(0)), &u, "mp4");
                f.width = width;
                f.height = height;
                f.vcodec = jstr(m, &["videoCodec"]).map(|c| if c == "H.264" { "avc1".into() } else { c });
                f.format_note = jstr(m, &["forcedLabel"]);
                f
            };
            f.language = Some(if audio_kind == "standard" { lang } else { format!("{lang}-{audio_kind}") });
            f.preference = Some(pref);
            if out.iter().any(|o| o.url == f.url) {
                continue;
            }
            // The same rendition can come from two CDNs: keep the ids unique.
            let base = f.format_id.clone();
            let mut n = 2;
            while out.iter().any(|o| o.format_id == f.format_id) {
                f.format_id = format!("{base}-{n}");
                n += 1;
            }
            out.push(f);
        }
    }
    out
}

pub(crate) fn subtitles_from(media: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in media["subtitles"].as_array().into_iter().flatten() {
        let lang = jstr(s, &["languageCode"]).unwrap_or_else(|| "deu".into());
        for src in s["sources"].as_array().into_iter().flatten() {
            let Some(u) = jstr(src, &["url"]) else { continue };
            let ext = match jstr(src, &["kind"]).as_deref() {
                Some("webvtt") => "vtt",
                Some("ebutt") => "ttml",
                _ => continue,
            };
            subs.entry(lang.clone()).or_default().push(Subtitle { url: u, ext: ext.into(), name: None });
        }
    }
    subs
}

/// A video from an ARD player media collection (`streams`, `subtitles`, `meta`), as the ARD stations' own sites
/// (NDR, MDR, ...) embed it in their pages. None when it lists no playable stream.
pub(crate) fn media_from_collection(mc: &Value, id: &str, extractor: &str, webpage_url: &str) -> Option<Media> {
    let formats = formats_from(mc);
    if formats.is_empty() {
        return None;
    }
    let meta = &mc["meta"];
    let ts = jstr(meta, &["broadcastedOnDateTime"]).and_then(|s| unix_from_iso(&s));
    let thumb = meta["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| jstr(i, &["url"]))
        .find(|u| !u.contains(".webp"))
        .map(|u| u.replace("{size}", "16x9").replace("{width}", "1280"));
    Some(Media {
        id: id.to_string(),
        title: jstr(meta, &["title"]).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| id.to_string()),
        extractor: extractor.into(),
        webpage_url: webpage_url.into(),
        description: jstr(meta, &["synopsis"]),
        channel: jstr(meta, &["seriesTitle"]),
        uploader: jstr(meta, &["publicationService", "name"]),
        duration: jnum(meta, &["durationSeconds"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        subtitles: subtitles_from(mc),
        formats,
        ..Default::default()
    })
}

/// A Mediathek show, series season or collection, as a playlist of its videos (and nested collections).
async fn extract_collection(http: &Http, url: &str, kind: &str, id: &str, season: Option<&str>, version: Option<&str>) -> Result<Extracted> {
    const PAGE: usize = 100;
    let api = if kind == "sammlung" { "compilations/ard" } else { "widgets/ard/asset" };
    let mut entries = Vec::new();
    let mut title = None;
    for page in 0..50 {
        let mut q = format!("https://api.ardmediathek.de/page-gateway/{api}/{id}?pageNumber={page}&pageSize={PAGE}");
        if let Some(s) = season {
            q.push_str(&format!(
                "&seasoned=true&seasonNumber={s}&withOriginalversion={}&withAudiodescription={}",
                version == Some("OV"),
                version == Some("AD")
            ));
        }
        let data = match http.get_json(&q, &[]).await {
            // Slug-named collections are pages of widgets: their teasers, all on one page.
            Err(e) if e.code == "NOT_FOUND" && kind == "sammlung" && page == 0 => {
                let pg = http.get_json(&format!("https://api.ardmediathek.de/page-gateway/pages/ard/compilation/{id}?embedded=true"), &[]).await?;
                let teasers: Vec<Value> = pg["widgets"].as_array().into_iter().flatten().flat_map(|w| w["teasers"].as_array().cloned().unwrap_or_default()).collect();
                json!({"title": pg["title"], "teasers": teasers})
            }
            r => r?,
        };
        title = title.or_else(|| jstr(&data, &["title"]));
        let teasers = data["teasers"].as_array().cloned().unwrap_or_default();
        for t in &teasers {
            let Some(item) = jstr(t, &["links", "target", "urlId"]).or_else(|| jstr(t, &["links", "target", "id"])).or_else(|| jstr(t, &["id"]))
            else {
                continue;
            };
            if item == id {
                continue;
            }
            let mode = if t["type"].as_str() == Some("compilation") { "sammlung" } else { "video" };
            entries.push(Entry {
                url: format!("https://www.ardmediathek.de/{mode}/{item}"),
                id: Some(item),
                title: jstr(t, &["longTitle"]).or_else(|| jstr(t, &["mediumTitle"])),
                duration: jnum(t, &["duration"]),
                ..Default::default()
            });
        }
        let total = jnum(&data, &["pagination", "totalElements"]).map(|n| n as usize).unwrap_or(0);
        if teasers.len() < PAGE || (page + 1) * PAGE >= total {
            break;
        }
    }
    let full_id = [Some(id), season, version].into_iter().flatten().collect::<Vec<_>>().join("_");
    Ok(Extracted::Playlist(Playlist {
        id: full_id.clone(),
        title: title.unwrap_or(full_id),
        extractor: "ARDMediathekCollection".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

async fn audiothek_query(http: &Http, query: &str, urn: &str) -> Result<Value> {
    let v = http.post_json("https://api.ardaudiothek.de/graphql", &json!({"query": query, "variables": {"id": urn}}), &[]).await?;
    Ok(v["data"].clone())
}

const AUDIOTHEK_ITEM: &str = "query($id: ID!) { item(id: $id) { audioList { href distributionType audioBitrate audioCodec } \
show { title } image { url1X1 } programSet { publicationService { organizationName } } description title duration startDate \
episodeNumber } }";

const AUDIOTHEK_SHOW: &str = "query($id: ID!) { show(id: $id) { title description items(filter: { isPublished: { equalTo: true } }) \
{ nodes { url id title duration } } } }";

/// Audio formats from an Audiothek item's `audioList` (the download and the streaming copy are often the same file).
fn audiothek_formats(item: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for a in item["audioList"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["href"]).map(|u| abs_url(&u)).filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let codec = jstr(a, &["audioCodec"]).unwrap_or_else(|| "mp3".into()).to_ascii_lowercase();
        let ext = url_ext(&u).filter(|e| e.len() <= 4).unwrap_or_else(|| if codec == "mp3" { "mp3".into() } else { "m4a".into() });
        let kind = jstr(a, &["distributionType"]).unwrap_or_else(|| "audio".into());
        let mut f = if ext == "m3u8" { Format::hls(&kind, &u) } else { Format::http(&kind, &u, &ext) }.audio_only(&codec);
        f.abr = jnum(a, &["audioBitrate"]);
        out.push(f);
    }
    out
}

async fn extract_audiothek(http: &Http, url: &str, show: bool, urn: &str) -> Result<Extracted> {
    if show {
        let data = audiothek_query(http, AUDIOTHEK_SHOW, urn).await?;
        let s = &data["show"];
        if !s.is_object() {
            return Err(ExtractError::unavailable("ARD Audiothek: show not found"));
        }
        let entries = s["items"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| {
                Some(Entry {
                    url: jstr(n, &["url"]).filter(|u| u.starts_with("http"))?,
                    id: jstr(n, &["id"]),
                    title: jstr(n, &["title"]),
                    duration: jnum(n, &["duration"]),
                    ..Default::default()
                })
            })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: urn.to_string(),
            title: jstr(s, &["title"]).unwrap_or_else(|| urn.to_string()),
            extractor: "ARDAudiothekPlaylist".into(),
            webpage_url: url.to_string(),
            entries,
            ..Default::default()
        }));
    }
    let data = audiothek_query(http, AUDIOTHEK_ITEM, urn).await?;
    let item = &data["item"];
    if !item.is_object() {
        return Err(ExtractError::unavailable("ARD Audiothek: episode not found"));
    }
    let formats = audiothek_formats(item);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ARD Audiothek: no audio for this episode"));
    }
    let ts = jstr(item, &["startDate"]).and_then(|s| unix_from_iso(&s));
    let thumb = jstr(item, &["image", "url1X1"]).map(|u| u.replace("{width}", "1200"));
    Ok(Extracted::Video(Media {
        id: urn.to_string(),
        title: jstr(item, &["title"]).unwrap_or_else(|| urn.to_string()),
        extractor: "ARDAudiothek".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        description: jstr(item, &["description"]),
        channel: jstr(item, &["show", "title"]),
        uploader: jstr(item, &["programSet", "publicationService", "organizationName"]),
        duration: jnum(item, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((show, urn)) = audiothek(url) {
        return extract_audiothek(http, url, show, &urn).await;
    }
    if item_id(url).is_none() {
        if let Some((kind, id, season, version)) = collection(url) {
            return extract_collection(http, url, &kind, &id, season.as_deref(), version.as_deref()).await;
        }
    }
    let display_id = item_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page: Value = http
        .get_json(&format!("https://api.ardmediathek.de/page-gateway/pages/ard/item/{display_id}?embedded=false&mcV6=true"), &[])
        .await?;
    let widgets = page["widgets"].as_array().cloned().unwrap_or_default();
    let player = widgets
        .iter()
        .find(|w| matches!(w["type"].as_str(), Some("player_ondemand" | "player_live")))
        .ok_or_else(|| ExtractError::unavailable("ARD Mediathek: no video on this page"))?;
    if player["blockedByFsk"].as_bool() == Some(true) {
        return Err(ExtractError::login("ARD Mediathek: only for age-verified users, or after 22:00 (German time)"));
    }
    let is_live = player["type"].as_str() == Some("player_live");
    let media = &player["mediaCollection"]["embedded"];
    let formats = formats_from(media);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ARD Mediathek: no streams for this video (expired or not yet online)"));
    }
    // Outside Germany, Austria and Switzerland the CDN redirects geo-blocked files to a placeholder clip.
    if media["isGeoBlocked"].as_bool() == Some(true) {
        if let Some(f) = formats.iter().find(|f| f.protocol == crate::extract::Protocol::Https) {
            if let Ok((final_url, _, _)) = http.probe(&f.url, &[("Range", "bytes=0-0")]).await {
                if final_url.contains("geoblocking") {
                    return Err(ExtractError::new("GEO_BLOCKED", "ARD Mediathek: this video plays only in Germany, Austria and Switzerland (try --proxy)"));
                }
            }
        }
    }
    let meta = &media["meta"];
    let id = jnum(&page, &["tracking", "atiCustomVars", "contentId"]).map(|n| (n as u64).to_string()).unwrap_or(display_id.clone());
    let ts = jstr(meta, &["broadcastedOnDateTime"]).and_then(|s| unix_from_iso(&s));
    let thumb = jstr(meta, &["images", "0", "url"]);
    let age = jstr(&page, &["fskRating"]).and_then(|s| s.trim_start_matches("FSK").parse().ok());
    Ok(Extracted::Video(Media {
        id,
        title: jstr(meta, &["title"]).or_else(|| jstr(&page, &["title"])).unwrap_or(display_id.clone()),
        extractor: "ard".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        description: jstr(meta, &["synopsis"]),
        channel: jstr(meta, &["clipSourceName"]),
        uploader: jstr(meta, &["publicationService", "name"]),
        duration: jnum(meta, &["durationSeconds"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        is_live: Some(is_live),
        age_limit: age,
        subtitles: subtitles_from(media),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_formats() {
        assert_eq!(
            item_id("https://www.ardmediathek.de/video/filme-im-mdr/liebe-auf-vier-pfoten/mdr-fernsehen/Y3JpZDovL21kci5kZS9zZW5kdW5nLzI4MjA0MC80MjIwOTEtNDAyNTM0").as_deref(),
            Some("Y3JpZDovL21kci5kZS9zZW5kdW5nLzI4MjA0MC80MjIwOTEtNDAyNTM0")
        );
        assert_eq!(item_id("https://www.ardmediathek.de/ard/player/Y3JpZDovL3dkci5kZS9CZWl0cmFnLWQ2NDJjYWEzLTMwZWYtNGI4NS1iMTI2LTU1N2UxYTcxOGIzOQ/").as_deref(), Some("Y3JpZDovL3dkci5kZS9CZWl0cmFnLWQ2NDJjYWEzLTMwZWYtNGI4NS1iMTI2LTU1N2UxYTcxOGIzOQ"));
        assert_eq!(item_id("https://www.ardmediathek.de/sendung/die-fallers/Y3JpZDovL3N3ci5kZS8yMzAyMDQ4"), None);
        let m = serde_json::json!({"streams": [{"kind": "main", "media": [
            {"url": "https://x/a_1280x720.mp4", "mimeType": "video/mp4", "audios": [{"kind": "standard", "languageCode": "deu"}], "maxHResolutionPx": 1280, "maxVResolutionPx": 720},
            {"url": "https://x/master.m3u8", "mimeType": "application/vnd.apple.mpegurl", "audios": [{"kind": "audio-description", "languageCode": "deu"}]}
        ]}], "subtitles": [{"languageCode": "deu", "sources": [{"kind": "webvtt", "url": "https://x/s.vtt"}]}]});
        let f = formats_from(&m);
        assert_eq!(f[0].height, Some(720));
        assert_eq!(f[0].preference, Some(0));
        assert_eq!(f[1].format_id, "hls-main-audio-description");
        assert_eq!(f[1].preference, Some(-5));
        assert_eq!(subtitles_from(&m)["deu"][0].ext, "vtt");
    }

    #[test]
    fn collections_and_audiothek() {
        assert_eq!(collection("https://www.ardmediathek.de/sammlung/schule-ohne-smartphone").map(|x| x.1), Some("schule-ohne-smartphone".into()));
        assert!(collection("https://www.ardmediathek.de/sendung/tatort-x").is_none());
        assert_eq!(
            collection("https://www.ardmediathek.de/serie/quiz/staffel-1-originalversion/Y3JpZDovL3dkci5kZS9vbmUvcXVpeg/1/OV"),
            Some(("serie".into(), "Y3JpZDovL3dkci5kZS9vbmUvcXVpeg".into(), Some("1".into()), Some("OV".into())))
        );
        assert_eq!(
            collection("https://www.ardmediathek.de/serie/babylon-berlin/staffel-1/Y3JpZDovL2Rhc2Vyc3RlLmRlL2JhYnlsb24tYmVybGlu/1/"),
            Some(("serie".into(), "Y3JpZDovL2Rhc2Vyc3RlLmRlL2JhYnlsb24tYmVybGlu".into(), Some("1".into()), None))
        );
        assert_eq!(
            collection("https://www.ardmediathek.de/sendung/tatort/Y3JpZDovL2Rhc2Vyc3RlLmRlL3RhdG9ydA").map(|x| x.1),
            Some("Y3JpZDovL2Rhc2Vyc3RlLmRlL3RhdG9ydA".into())
        );
        assert_eq!(collection("https://www.ardmediathek.de/ard/sammlung/team-muenster/5JpTzLSbWUAK8184IOvEir/").map(|x| x.0), Some("sammlung".into()));
        assert!(collection("https://www.ardmediathek.de/video/x/Y3JpZDovL21kci5kZS9zZW5kdW5nLzI4MjA0MC80MjIwOTEtNDAyNTM0").is_none());
        assert!(matches("https://www.ardmediathek.de/ard/sendung/doctor-who/Y3JpZDovL3dkci5kZS9vbmUvZG9jdG9yIHdobw/"));
        assert_eq!(
            audiothek("https://www.ardaudiothek.de/episode/urn:ard:episode:eabead1add170e93/"),
            Some((false, "urn:ard:episode:eabead1add170e93".into()))
        );
        assert_eq!(audiothek("https://www.ardsounds.de/episode/urn:ard:extra:d2fe7303d2dcbf5d/").map(|x| x.0), Some(false));
        assert_eq!(
            audiothek("https://www.ardaudiothek.de/sendung/mia-insomnia/urn:ard:show:c405aa26d9a4060a/"),
            Some((true, "urn:ard:show:c405aa26d9a4060a".into()))
        );
        assert!(audiothek("https://www.ardaudiothek.de/sendung/mia-insomnia/urn:ard:episode:c405aa26d9a4060a/").is_none());
        let item = serde_json::json!({"audioList": [
            {"href": "//x.akamaihd.net/podcast/a.mp3", "distributionType": "download", "audioBitrate": 256, "audioCodec": "MP3"},
            {"href": "//x.akamaihd.net/podcast/a.mp3", "distributionType": "onDemand", "audioBitrate": 256, "audioCodec": "MP3"}]});
        let f = audiothek_formats(&item);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].url.as_str(), f[0].ext.as_str(), f[0].vcodec.as_deref()), ("https://x.akamaihd.net/podcast/a.mp3", "mp3", Some("none")));
        let mc = serde_json::json!({"streams": [{"kind": "main", "isAudioOnly": true, "media": [
            {"url": "https://x/a.mp3", "mimeType": "audio/mpeg", "audios": [{"kind": "standard", "languageCode": "de"}]}]}],
            "meta": {"title": "T", "durationSeconds": 60}});
        let m = media_from_collection(&mc, "id1", "ndr", "https://x/").unwrap();
        assert_eq!((m.title.as_str(), m.formats[0].ext.as_str(), m.formats[0].vcodec.as_deref()), ("T", "mp3", Some("none")));
    }
}
