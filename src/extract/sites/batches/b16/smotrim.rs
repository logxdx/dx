//! Smotrim (VGTRK: `smotrim.ru`, `player.smotrim.ru`, `vgtrk.com`): videos (`/video/<id>`, `/iframe/video/id/<id>`),
//! audio (`/audio/<id>`), live TV and radio channels (`/channel/<id>`, `/live/<uuid>`, `/iframe/audio-live/id/<id>`)
//! through the player's API (`player-api.smotrim.ru/api/v1/<kind>/<id>`), and brands as playlists (all episodes from
//! the site's GraphQL; a season page's own episode links). yt-dlp's older `player.smotrim.ru/iframe/data...` API and
//! `smotrim.ru/api/videos` listing are gone; this follows the current web player.

use crate::extract::util::{jnum, jstr, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://player-api.smotrim.ru/api/v1";
const GRAPHQL: &str = "https://apis.smotrim.ru/graphql";

#[derive(Debug, PartialEq)]
enum Target {
    Video(String),
    Audio(String),
    /// `channel`, `live` or `audio-live`, and the id or UUID.
    Live(String, String),
    /// Brand id, season slug.
    Brand(String, Option<String>),
    Podcast(String),
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn target(url: &str) -> Option<Target> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let full = u.host_str()?.to_ascii_lowercase();
    let p = path_parts(url);
    let mut p: Vec<&str> = p.iter().map(String::as_str).collect();
    let smotrim = matches!(full.as_str(), "smotrim.ru" | "www.smotrim.ru" | "player.smotrim.ru");
    let live_host = smotrim || matches!(full.as_str(), "testplayer.smotrim.ru" | "vgtrk.com" | "www.vgtrk.com" | "player.vgtrk.com" | "testplayer.vgtrk.com");
    if full == "smotrim.ru" || full == "www.smotrim.ru" {
        match p.as_slice() {
            ["brand", id] if digits(id) => return Some(Target::Brand(id.to_string(), None)),
            ["brand", id, season] if digits(id) => return Some(Target::Brand(id.to_string(), Some(season.to_string()))),
            ["podcast", id, ..] if digits(id) => return Some(Target::Podcast(id.to_string())),
            _ => {}
        }
    }
    if !live_host {
        return None;
    }
    if p.first() == Some(&"iframe") {
        p.remove(0);
    }
    let (kind, rest) = p.split_first()?;
    let rest: &[&str] = match rest {
        ["id" | "uid", r @ ..] => r,
        r => r,
    };
    let [id] = rest else { return None };
    match *kind {
        "video" if smotrim && digits(id) => Some(Target::Video(id.to_string())),
        "audio" if smotrim && digits(id) => Some(Target::Audio(id.to_string())),
        "channel" | "live" | "audio-live" if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') => {
            Some(Target::Live(kind.to_string(), id.to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Video(id) => item(http, "video", &id, None).await,
        Target::Audio(id) => item(http, "audio", &id, None).await,
        Target::Live(kind, id) => live(http, &kind, &id).await,
        Target::Brand(id, season) => brand(http, url, &id, season.as_deref()).await,
        Target::Podcast(id) => {
            // Old podcast (rubric) links now redirect to a brand page when one exists.
            let (final_url, _) = http.get_text(url, &[]).await.map_err(|e| {
                if e.code == "NOT_FOUND" { ExtractError::unavailable(format!("Smotrim: podcast {id} no longer exists")) } else { e }
            })?;
            match target(&final_url) {
                Some(Target::Brand(b, s)) => brand(http, &final_url, &b, s.as_deref()).await,
                _ => Err(ExtractError::unavailable(format!("Smotrim: podcast {id} no longer exists"))),
            }
        }
    }
}

/// The player API's answer for `kind/id`, or why it refused.
async fn api(http: &Http, kind: &str, id: &str) -> Result<Value> {
    let (status, v) = http
        .get_json_status(&format!("{API}/{kind}/{id}"), &[("Referer", "https://player.smotrim.ru/"), ("Origin", "https://player.smotrim.ru")])
        .await
        .map_err(|e| if e.code == "HTTP_STATUS" { ExtractError::unavailable(format!("Smotrim: {kind} {id} does not exist")) } else { e })?;
    api_error(&v, status)?;
    Ok(v["data"].clone())
}

fn api_error(v: &Value, status: u16) -> Result<()> {
    let st = jstr(v, &["status"]).unwrap_or_default();
    if st == "OK" && v["data"].is_object() {
        return Ok(());
    }
    let notice = jstr(v, &["notice"]).unwrap_or_else(|| format!("the player answered {st} ({status})"));
    let up = st.to_ascii_uppercase();
    Err(if up.contains("GEO") || up.contains("REGION") || up.contains("COUNTRY") {
        ExtractError::new("GEO_BLOCKED", format!("Smotrim: {notice} (available in Russia only)"))
    } else if up.contains("AUTH") || up.contains("TARIFF") || up.contains("SUBSCRI") || up.contains("LOCK") {
        ExtractError::login(format!("Smotrim: {notice}"))
    } else {
        ExtractError::unavailable(format!("Smotrim: {notice}"))
    })
}

fn formats(d: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(m3u8) = jstr(d, &["streams", "m3u8"]).filter(|u| u.starts_with("http")) {
        out.push(Format::hls("hls", &m3u8));
    }
    for v in d["directLinks"]["video"].as_array().into_iter().flatten() {
        let Some(link) = jstr(v, &["link"]).filter(|u| u.starts_with("http")) else { continue };
        let q = jnum(v, &["quality"]).map(|q| q as u32);
        let mut f = Format::http(&format!("http-{}", jstr(v, &["name"]).unwrap_or_else(|| q.unwrap_or(0).to_string())), &link, "mp4");
        f.height = q;
        out.push(f);
    }
    let mp3 = jstr(d, &["directLinks", "audio"]).or_else(|| jstr(d, &["streams", "mp3"])).filter(|u| u.starts_with("http"));
    if let Some(a) = mp3 {
        out.push(Format::http("mp3", &a, "mp3").audio_only("mp3"));
    }
    out
}

fn poster(v: &Value) -> Option<String> {
    ["large", "medium", "small"].iter().find_map(|k| jstr(v, &[k])).filter(|u| u.starts_with("http"))
}

async fn item(http: &Http, kind: &str, id: &str, display: Option<&str>) -> Result<Extracted> {
    let d = api(http, kind, id).await?;
    let fmts = formats(&d);
    if fmts.is_empty() {
        return Err(ExtractError::unavailable("Smotrim: this item has no streams"));
    }
    // Programmes limited to Russia get a signed playlist link that the CDN then refuses (403) elsewhere.
    if let [only] = fmts.as_slice() {
        if only.protocol == crate::extract::Protocol::M3u8 {
            if let Err(e) = http.get_text(&only.url, &[]).await {
                if e.code == "HTTP_FORBIDDEN" {
                    return Err(ExtractError::new("GEO_BLOCKED", "Smotrim: the stream was refused here; this programme is available in Russia only"));
                }
            }
        }
    }
    let typ = jstr(&d, &["type"]).unwrap_or_default();
    let brand = jstr(&d, &["brand", "title"]);
    let title = jstr(&d, &["episode", "title"])
        .filter(|t| !t.trim().is_empty())
        .or_else(|| jstr(&d, &["fragment", "title"]))
        .or_else(|| jstr(&d, &["title"]))
        .or_else(|| (typ == "trailer").then(|| "Трейлер".to_string()))
        .or_else(|| brand.clone())
        .unwrap_or_else(|| id.to_string());
    let ts = jstr(&d, &["episode", "airDate"]).and_then(|t| crate::extract::util::unix_from_iso(&t));
    let is_audio = kind == "audio";
    Ok(Extracted::Video(Media {
        id: jnum(&d, &["publicId"]).map(|n| (n as u64).to_string()).unwrap_or_else(|| display.unwrap_or(id).to_string()),
        title,
        extractor: if is_audio { "smotrim:audio".into() } else { "smotrim".into() },
        webpage_url: format!("https://smotrim.ru/{kind}/{id}"),
        channel: brand,
        duration: jnum(&d, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        age_limit: jnum(&d, &["ageRestriction"]).map(|a| a as u32),
        thumbnail: poster(&d["episode"]["splash"]).or_else(|| poster(&d["brand"]["poster"])),
        formats: fmts,
        ..Default::default()
    }))
}

/// The channel a player UUID stands for (`player.smotrim.ru/uuid_channel_map.json`).
async fn channel_for_uuid(http: &Http, uuid: &str) -> Option<String> {
    let map = http.get_json("https://player.smotrim.ru/uuid_channel_map.json", &[]).await.ok()?;
    map.as_array()?
        .iter()
        .find(|e| jstr(e, &["UUID"]).is_some_and(|u| u.eq_ignore_ascii_case(uuid)))
        .and_then(|e| jnum(e, &["CHANNEL_ID"]))
        .map(|n| (n as u64).to_string())
}

async fn live(http: &Http, kind: &str, id: &str) -> Result<Extracted> {
    let (api_kind, api_id) = match kind {
        "live" if !digits(id) => match channel_for_uuid(http, id).await {
            Some(ch) => ("channel", ch),
            None => ("live", id.to_string()),
        },
        "live" => ("live", id.to_string()),
        // Radio channels (`audio-live`) are channels in the current API.
        _ => ("channel", id.to_string()),
    };
    let d = match api(http, api_kind, &api_id).await {
        Err(e) if api_kind == "live" && digits(&api_id) => api(http, "channel", &api_id).await.map_err(|_| e)?,
        r => r?,
    };
    let fmts = formats(&d);
    if fmts.is_empty() {
        return Err(ExtractError::unavailable("Smotrim: the channel gave no stream"));
    }
    let name = jstr(&d, &["title"]).unwrap_or_else(|| id.to_string());
    let programme = jstr(&d, &["epg", "programName"]);
    Ok(Extracted::Video(Media {
        id: jnum(&d, &["id"]).map(|n| (n as u64).to_string()).unwrap_or_else(|| api_id.clone()),
        title: match programme {
            Some(p) => format!("{name}: {p}"),
            None => name.clone(),
        },
        extractor: "smotrim:live".into(),
        webpage_url: jstr(&d, &["shareLink"]).unwrap_or_else(|| format!("https://smotrim.ru/channel/{api_id}")),
        channel: Some(name),
        thumbnail: poster(&d["splash"]),
        is_live: Some(true),
        formats: fmts,
        ..Default::default()
    }))
}

/// `/video/<id>` and `/audio/<id>` links on a page, in order, once each.
fn page_links(html: &str) -> Vec<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"href="(?:https://smotrim\.ru)?/(video|audio)/(\d+)""#).unwrap());
    let mut seen = std::collections::HashSet::new();
    re.captures_iter(html)
        .filter(|c| seen.insert(c[2].to_string()))
        .map(|c| (c[1].to_string(), c[2].to_string()))
        .collect()
}

async fn brand(http: &Http, url: &str, id: &str, season: Option<&str>) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let title = meta(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| id.to_string());
    let mut entries: Vec<Entry> = Vec::new();
    if season.is_some() {
        entries = page_links(&html)
            .into_iter()
            .map(|(k, i)| Entry { url: format!("https://smotrim.ru/{k}/{i}"), id: Some(i), ..Default::default() })
            .collect();
    } else {
        let brand_id: i64 = id.parse().unwrap_or(0);
        for page in 1..=100 {
            let body = json!({
                "operationName": "EpisodesQuery",
                "query": "query EpisodesQuery($brandId: Int, $first: Int!, $page: Int) { episodesFilter(brand_id: $brandId, orderBy: {column: EPISODES_AIR_DATE, order: ASC}, first: $first, page: $page) { ... on EpisodePaginator { data { ... on Episode { id title fullVideo { publicId duration } audio { publicId duration } } } paginatorInfo { hasMorePages } } } }",
                "variables": {"brandId": brand_id, "first": 50, "page": page},
            });
            // The site's GraphQL gateway wants its cache-key query (`page`, `body`, `vars`) on every request.
            let gql = format!("{GRAPHQL}?page=EpisodesQuery&body=EpisodesQuery&vars={brand_id}-{page}");
            let v = http.post_json(&gql, &body, &[("Origin", "https://smotrim.ru"), ("Referer", "https://smotrim.ru/")]).await?;
            let list = &v["data"]["episodesFilter"];
            for e in list["data"].as_array().into_iter().flatten() {
                let (kind, media) = if e["fullVideo"].is_object() { ("video", &e["fullVideo"]) } else { ("audio", &e["audio"]) };
                let Some(pid) = jnum(media, &["publicId"]) else { continue };
                entries.push(Entry {
                    url: format!("https://smotrim.ru/{kind}/{}", pid as u64),
                    id: Some((pid as u64).to_string()),
                    title: jstr(e, &["title"]),
                    duration: jnum(media, &["duration"]),
                    uploader: None,
                });
            }
            if list["paginatorInfo"]["hasMorePages"] != Value::Bool(true) {
                break;
            }
        }
        if entries.is_empty() {
            entries = page_links(&html)
                .into_iter()
                .map(|(k, i)| Entry { url: format!("https://smotrim.ru/{k}/{i}"), id: Some(i), ..Default::default() })
                .collect();
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("Smotrim: this brand lists no episodes"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title,
        extractor: "smotrim:playlist".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(target("https://smotrim.ru/video/1539617"), Some(Target::Video("1539617".into())));
        assert_eq!(target("https://player.smotrim.ru/iframe/video/id/2988590"), Some(Target::Video("2988590".into())));
        assert_eq!(target("https://smotrim.ru/audio/2573986"), Some(Target::Audio("2573986".into())));
        assert_eq!(target("https://player.smotrim.ru/iframe/audio/id/2860468"), Some(Target::Audio("2860468".into())));
        assert_eq!(target("https://smotrim.ru/channel/76"), Some(Target::Live("channel".into(), "76".into())));
        assert_eq!(
            target("https://player.smotrim.ru/iframe/live/uid/381308c7-a066-4c4f-9656-83e2e792a7b4"),
            Some(Target::Live("live".into(), "381308c7-a066-4c4f-9656-83e2e792a7b4".into()))
        );
        assert_eq!(target("https://smotrim.ru/live/19201"), Some(Target::Live("live".into(), "19201".into())));
        assert_eq!(target("https://player.smotrim.ru/iframe/audio-live/id/81"), Some(Target::Live("audio-live".into(), "81".into())));
        assert_eq!(target("https://testplayer.vgtrk.com/iframe/live/id/19201"), Some(Target::Live("live".into(), "19201".into())));
        assert_eq!(target("https://smotrim.ru/brand/64356"), Some(Target::Brand("64356".into(), None)));
        assert_eq!(target("https://smotrim.ru/brand/65293/3-sezon"), Some(Target::Brand("65293".into(), Some("3-sezon".into()))));
        assert_eq!(target("https://smotrim.ru/podcast/8021"), Some(Target::Podcast("8021".into())));
        assert_eq!(target("https://smotrim.ru/article/2813445"), None);
        assert_eq!(target("https://vgtrk.com/video/1"), None);
        assert_eq!(target("https://example.com/video/1"), None);
    }

    #[test]
    fn api_answers() {
        let ok: Value = serde_json::from_str(r#"{"status":"OK","data":{"publicId":1539617,"type":"full_video",
            "streams":{"m3u8":"https://vod.smotrim.ru/a/playlist.m3u8?sign=x"},
            "directLinks":{"audio":null,"video":[{"quality":528,"name":"528p","link":"https://vod.smotrim.ru/high.mp4"}]}}}"#).unwrap();
        assert!(api_error(&ok, 200).is_ok());
        let f = formats(&ok["data"]);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].height, Some(528));
        assert_eq!(f[1].format_id, "http-528p");
        let audio: Value = serde_json::from_str(r#"{"streams":{"mp3":"https://podcast.smotrim.ru/a.mp3"},"directLinks":{"audio":"https://podcast.smotrim.ru/a.mp3","video":[]}}"#).unwrap();
        let f = formats(&audio);
        assert_eq!(f.len(), 1);
        assert!(f[0].is_audio_only());
        let gone: Value = serde_json::from_str(r#"{"status":"LIVE_NOT_FOUND","notice":"Это видео недоступно","data":null}"#).unwrap();
        assert_eq!(api_error(&gone, 200).unwrap_err().code, "VIDEO_UNAVAILABLE");
        let geo: Value = serde_json::from_str(r#"{"status":"GEO_BLOCKED","notice":"Недоступно в вашем регионе","data":null}"#).unwrap();
        assert_eq!(api_error(&geo, 200).unwrap_err().code, "GEO_BLOCKED");
    }

    #[test]
    fn season_links() {
        let html = r#"<a href="/video/3064221" class="x"></a><a href="/video/3064221"></a><a href="https://smotrim.ru/audio/5"></a>"#;
        assert_eq!(page_links(html), vec![("video".into(), "3064221".into()), ("audio".into(), "5".into())]);
    }
}
