//! DR TV (`dr.dk/drtv/episode/<slug>_<id>`, `/drtv/program/...`, `/drtv/se/...`): the item's metadata from DR's
//! catalogue API and its streams from the account API with the anonymous token DR's apps use. The standard picture
//! ranks first; audio description, spoken subtitles and sign language versions follow. Programmes DR may only show in
//! Denmark answer GEO_BLOCKED from elsewhere.
//!
//! Also the live channels (`dr.dk/drtv/kanal/<slug>_<id>`, the old `dr.dk/tv/live/<channel>`: the channel item's HLS
//! links, Denmark only), seasons (`/drtv/saeson/<slug>_<id>`) and series (`/drtv/serie/<slug>_<id>`) as playlists
//! through DR's page API, and the old `dr.dk/tv/se/...` links, which are read for the item they lead to.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_after, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::{json, Value};

const PAGE_API: &str = "https://production-cdn.dr-massive.com/api/page?device=web_browser&item_detail_expand=all&lang=da&max_list_prefetch=3&path=";

#[derive(Debug, PartialEq)]
enum Other {
    /// A live channel: (channel item id).
    Live(String),
    /// `saeson`/`serie` and the `<slug>_<id>` path segment.
    Collection(String, String),
    /// `dr.dk/tv/se/...`: an old programme link.
    Legacy,
}

/// The channel item ids of DR's TV channels, for the old `tv/live/<channel>` links.
const CHANNELS: &[(&str, &str)] = &[("dr1", "20875"), ("dr2", "20876"), ("dr-ultra", "20887"), ("dr-ramasjang", "20892"), ("p3", "20874")];

fn other(url: &str) -> Option<Other> {
    if !matches!(host(url).as_str(), "dr.dk" | "dr-massive.com") {
        return None;
    }
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    let slug_id = |s: &str| s.rsplit_once('_').filter(|(a, b)| !a.is_empty() && !b.is_empty() && b.chars().all(|c| c.is_ascii_digit())).map(|(_, b)| b.to_string());
    match ps.as_slice() {
        ["drtv", "kanal", s, ..] => slug_id(s).map(Other::Live),
        ["tv" | "TV", "live", ch, ..] => CHANNELS.iter().find(|(n, _)| n == ch).map(|(_, id)| Other::Live(id.to_string())),
        ["drtv", k @ ("saeson" | "serie"), s, ..] if slug_id(s).is_some() => Some(Other::Collection(k.to_string(), s.to_string())),
        ["tv", "se", _, ..] => Some(Other::Legacy),
        _ => None,
    }
}

/// A season's episodes or a series' seasons, from DR's page API answer.
fn collection_entries(data: &Value, kind: &str) -> (Option<String>, Vec<Entry>) {
    let item = &data["entries"][0]["item"];
    let list = if kind == "saeson" { &item["episodes"]["items"] } else { &item["show"]["seasons"]["items"] };
    let entries = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let path = jstr(e, &["path"])?;
            Some(Entry { url: format!("https://www.dr.dk/drtv{path}"), id: jstr(e, &["id"]), title: jstr(e, &["title"]), duration: jnum(e, &["duration"]), ..Default::default() })
        })
        .collect();
    (jstr(item, &["title"]), entries)
}

async fn extract_collection(http: &Http, url: &str, kind: &str, seg: &str) -> Result<Extracted> {
    let data = http.get_json(&format!("{PAGE_API}/{kind}/{seg}"), &[]).await?;
    let (title, mut entries) = collection_entries(&data, kind);
    if kind == "serie" {
        // Each season's episodes, so the series is one flat list.
        let seasons = std::mem::take(&mut entries);
        for s in seasons {
            let path = s.url.trim_start_matches("https://www.dr.dk/drtv");
            match http.get_json(&format!("{PAGE_API}{path}"), &[]).await {
                Ok(d) => entries.extend(collection_entries(&d, "saeson").1),
                Err(_) => entries.push(s),
            }
        }
    }
    let id = seg.rsplit_once('_').map(|(_, b)| b.to_string()).unwrap_or_else(|| seg.to_string());
    Ok(Extracted::Playlist(Playlist {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: if kind == "saeson" { "drtv:season" } else { "drtv:series" }.into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

/// The live HLS links of a channel item (`customFields.hlsURL`, with and without subtitles).
fn live_formats(item: &Value) -> Vec<Format> {
    let cf = &item["customFields"];
    let mut out: Vec<Format> = Vec::new();
    for (key, id, pref) in [("hlsURL", "hls", 0), ("hlsWithSubtitlesURL", "hls-subtitles", -1), ("hlsSynURL", "hls-SpokenSubtitles", -2)] {
        let Some(u) = jstr(cf, &[key]).filter(|u| u.starts_with("http")) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let mut f = Format::hls(id, &u);
        f.preference = Some(pref);
        out.push(f);
    }
    out
}

async fn extract_live(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let item = http.get_json(&format!("https://production-cdn.dr-massive.com/api/items/{id}?device=web_browser&expand=all&lang=da&sub=Anonymous"), &[]).await?;
    let formats = live_formats(&item);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("DR TV: no live stream for this channel"));
    }
    if let Err(e) = http.get_text(&formats[0].url, &[]).await {
        if matches!(e.code, "HTTP_FORBIDDEN" | "GEO_BLOCKED") {
            return Err(ExtractError::new("GEO_BLOCKED", "DR TV: the live channels play only in Denmark (try --proxy)"));
        }
    }
    let title = jstr(&item, &["title"]).unwrap_or_else(|| id.to_string());
    Ok(Extracted::Video(Media {
        id: jstr(&item, &["channelShortCode"]).map(|c| c.to_ascii_lowercase()).unwrap_or_else(|| id.to_string()),
        title,
        extractor: "drtv:live".into(),
        webpage_url: url.to_string(),
        is_live: Some(true),
        thumbnail: jstr(&item, &["images", "logo"]),
        formats,
        ..Default::default()
    }))
}

/// An old `dr.dk/tv/se/...` link: the DR TV item it now leads to (redirect, or the page's `window.__data`).
async fn extract_legacy(http: &Http, url: &str) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if let Some(id) = item_id(&final_url) {
        return extract_item(http, &final_url, &id).await;
    }
    let data = json_after(&html, "window.__data =").or_else(|| json_after(&html, "window.__data="));
    let mut paths = Vec::new();
    if let Some(d) = &data {
        crate::extract::util::find_values(&d["cache"]["page"], "path", &mut paths);
    }
    let id = paths
        .iter()
        .filter_map(|p| p.as_str())
        .find_map(|p| item_id(&format!("https://www.dr.dk/drtv{p}")))
        .ok_or_else(|| ExtractError::unavailable("DR TV: this programme is no longer online"))?;
    extract_item(http, url, &id).await
}

fn item_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "dr.dk" | "dr-massive.com") {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("drtv") || !matches!(p.get(1).map(String::as_str), Some("se" | "episode" | "program")) {
        return None;
    }
    let (_, id) = p.get(2)?.rsplit_once('_')?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

pub fn matches(url: &str) -> bool {
    item_id(url).is_some() || other(url).is_some()
}

/// A random version-4 UUID for the anonymous sign-in (DR wants a device id).
fn device_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

fn sub_lang(lang: &str) -> &str {
    match lang {
        "DanishLanguageSubtitles" => "da",
        "ForeignLanguageSubtitles" => "da_foreign",
        "CombinedLanguageSubtitles" => "da_combined",
        l => l,
    }
}

fn formats_and_subs(streams: &[Value]) -> (Vec<Format>, std::collections::BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    let mut subs: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    for s in streams {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let service = jstr(s, &["accessService"]).unwrap_or_default();
        let special = matches!(service.as_str(), "SpokenSubtitles" | "SignLanguage" | "VisuallyInterpreted");
        let kind = jstr(s, &["format"]).unwrap_or_else(|| "hls".into());
        let kind = kind.rsplit('/').next().unwrap_or("hls");
        let mut f = Format::hls(&if service.is_empty() || service == "StandardVideo" { kind.to_string() } else { format!("{kind}-{service}") }, &u);
        f.preference = Some(match service.as_str() {
            "StandardVideo" | "" => 0,
            _ if special => -2,
            _ => -1,
        });
        f.format_note = (!service.is_empty()).then(|| service.clone());
        formats.push(f);
        let suffix = if special { format!("-{service}") } else { String::new() };
        for t in s["subtitles"].as_array().into_iter().flatten() {
            let Some(link) = jstr(t, &["link"]) else { continue };
            let key = format!("{}{suffix}", sub_lang(&jstr(t, &["language"]).unwrap_or_else(|| "da".into())));
            let list = subs.entry(key).or_default();
            if !list.iter().any(|x| x.url == link) {
                list.push(Subtitle { url: link, ext: "vtt".into(), name: None });
            }
        }
    }
    (formats, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = item_id(url) {
        return extract_item(http, url, &id).await;
    }
    match other(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Other::Live(id) => extract_live(http, url, &id).await,
        Other::Collection(kind, seg) => extract_collection(http, url, &kind, &seg).await,
        Other::Legacy => extract_legacy(http, url).await,
    }
}

async fn extract_item(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let id = id.to_string();
    let item: Value = http
        .get_json(
            &format!(
                "https://production-cdn.dr-massive.com/api/items/{id}?device=web_browser&expand=all&ff=idp,ldp,rpt&geoLocation=dk&isDeviceAbroad=false&lang=da&segments=drtv,optedout&sub=Anonymous"
            ),
            &[],
        )
        .await?;
    let tokens = http
        .post_json(
            "https://isl.dr-massive.com/api/authorization/anonymous-sso?device=phone_android&lang=da&supportFallbackToken=true",
            &json!({"deviceId": device_id(), "scopes": ["Catalog"], "optout": true}),
            &[],
        )
        .await?;
    let token = tokens
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["type"].as_str() == Some("UserAccount"))
        .and_then(|t| jstr(t, &["value"]))
        .ok_or_else(|| ExtractError::parse("DR TV: no anonymous token"))?;
    let streams = http
        .get_json_status(
            &format!("https://production.dr-massive.com/api/account/items/{id}/videos?delivery=stream&device=web_browser&ff=idp,ldp,rpt&lang=da&resolution=HD-1080&sub=Anonymous"),
            &[("authorization", &format!("Bearer {token}"))],
        )
        .await
        .map(|(_, v)| v)?;
    let (formats, subtitles) = formats_and_subs(streams.as_array().map(Vec::as_slice).unwrap_or(&[]));
    let geo = item["season"]["customFields"]["IsGeoRestricted"].as_bool() == Some(true)
        || item["customFields"]["IsGeoRestricted"].as_bool() == Some(true);
    if formats.is_empty() {
        if geo {
            return Err(ExtractError::new("GEO_BLOCKED", "DR TV: this programme plays only in Denmark (try --proxy)"));
        }
        let msg = jstr(&streams, &["message"]).unwrap_or_else(|| "no streams for this programme".into());
        return Err(ExtractError::unavailable(format!("DR TV: {msg}")));
    }
    if geo {
        if let Err(e) = http.get_text(&formats[0].url, &[]).await {
            if e.code == "HTTP_FORBIDDEN" {
                return Err(ExtractError::new("GEO_BLOCKED", "DR TV: this programme plays only in Denmark (try --proxy)"));
            }
        }
    }
    let ts = jstr(&item, &["customFields", "AvailableFrom"]).and_then(|s| unix_from_iso(&s));
    let thumb = jstr(&item, &["images", "wallpaper"]);
    let vid = jstr(&item, &["customId"]).map(|c| c.rsplit(':').next().unwrap_or(&c).to_string()).unwrap_or(id.clone());
    Ok(Extracted::Video(Media {
        id: vid,
        title: jstr(&item, &["title"]).unwrap_or(id.clone()),
        extractor: "drtv".into(),
        webpage_url: url.to_string(),
        description: jstr(&item, &["description"]),
        channel: jstr(&item, &["season", "show", "title"]),
        duration: jnum(&item, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_streams() {
        assert_eq!(item_id("https://www.dr.dk/drtv/episode/matador_-vi-vil-fred-her-til-lands_540746").as_deref(), Some("540746"));
        assert_eq!(item_id("https://www.dr.dk/drtv/serie/matador_1234"), None);
        let d = device_id();
        assert_eq!((d.len(), &d[14..15]), (36, "4"));
        let s = serde_json::json!([
            {"format": "video/hls", "accessService": "StandardVideo", "url": "https://x/master.m3u8",
             "subtitles": [{"link": "https://x/da.vtt", "language": "CombinedLanguageSubtitles"}]},
            {"format": "video/hls", "accessService": "SignLanguage", "url": "https://x/sl.m3u8", "subtitles": []}]);
        let (f, subs) = formats_and_subs(s.as_array().unwrap());
        assert_eq!((f[0].format_id.as_str(), f[0].preference), ("hls", Some(0)));
        assert_eq!((f[1].format_id.as_str(), f[1].preference), ("hls-SignLanguage", Some(-2)));
        assert!(subs.contains_key("da_combined"));
    }

    #[test]
    fn live_seasons_and_series() {
        assert_eq!(other("https://www.dr.dk/tv/live/dr1"), Some(Other::Live("20875".into())));
        assert_eq!(other("https://www.dr.dk/drtv/kanal/dr2_20876"), Some(Other::Live("20876".into())));
        assert_eq!(other("https://www.dr.dk/drtv/saeson/frank-and-kastaniegaarden_9008"), Some(Other::Collection("saeson".into(), "frank-and-kastaniegaarden_9008".into())));
        assert_eq!(other("https://www.dr.dk/drtv/serie/frank-and-kastaniegaarden_6954"), Some(Other::Collection("serie".into(), "frank-and-kastaniegaarden_6954".into())));
        assert_eq!(other("https://www.dr.dk/tv/se/boern/ultra/klassen-ultra/klassen-darlig-taber-10"), Some(Other::Legacy));
        assert_eq!(other("https://www.dr.dk/tv/live/unknown"), None);
        assert!(matches("https://dr-massive.com/drtv/se/bonderoeven_71769"));
        let d = serde_json::json!({"entries": [{"item": {"title": "Frank", "episodes": {"items": [{"path": "/episode/frank_53167", "title": "E1", "id": "53167"}]},
            "show": {"seasons": {"items": [{"path": "/saeson/frank_9008", "title": "S1"}]}}}}]});
        let (t, e) = collection_entries(&d, "saeson");
        assert_eq!((t.as_deref(), e[0].url.as_str()), (Some("Frank"), "https://www.dr.dk/drtv/episode/frank_53167"));
        assert_eq!(collection_entries(&d, "serie").1[0].url, "https://www.dr.dk/drtv/saeson/frank_9008");
        let item = serde_json::json!({"customFields": {"hlsURL": "https://x/a.m3u8", "hlsAlternativeURL": "https://y/a.m3u8", "hlsWithSubtitlesURL": "https://x/t.m3u8"}});
        assert_eq!(live_formats(&item).iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "hls-subtitles"]);
    }
}
