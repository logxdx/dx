//! NRK TV and NRK Radio (`tv.nrk.no/.../<PRF-id>`, `radio.nrk.no/...`, `tv.nrksuper.no/...`, `nrk.no/video/PS*<id>`,
//! live `tv.nrk.no/direkte/<channel>`), through NRK's playback API (`psapi.nrk.no`): the HLS manifest (all
//! renditions, not the adaptive subset the player asks for), MP3 for radio, and the WebVTT subtitles. Programmes NRK
//! may only show in Norway answer GEO_BLOCKED from elsewhere; encrypted assets are skipped (DRM_PROTECTED when that is
//! all there is).
//!
//! Also the catalogue pages as playlists (series, seasons and podcasts on `tv.nrk.no` / `radio.nrk.no`, through
//! the catalogue API), podcast episodes (`l_<uuid>`), episode pages named by season and number, NRK Skole media and
//! the videos of `nrk.no` articles.

use crate::extract::util::{date_from_unix, host, jstr, parse_duration, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const ACCEPT: &str = "application/vnd.nrk.psapi+json; version=9; player=tv-player; device=player-core";

/// (id, is a live channel).
fn ids(url: &str) -> Option<(String, bool)> {
    static EP: OnceLock<Regex> = OnceLock::new();
    let ep = EP.get_or_init(|| Regex::new(r"^[a-zA-Z]{4}\d{8}$").unwrap());
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "tv.nrk.no" | "radio.nrk.no" | "tv.nrksuper.no" | "nrksuper.no" => {
            if p.first().map(String::as_str) == Some("direkte") {
                return p.get(1).map(|c| (c.clone(), true));
            }
            // Podcast episodes: `radio.nrk.no/podkast/<show>/[sesong/<s>/]l_<uuid>`.
            static POD: OnceLock<Regex> = OnceLock::new();
            let pod = POD.get_or_init(|| Regex::new(r"^l_[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$").unwrap());
            if h == "radio.nrk.no" && matches!(p.first().map(String::as_str), Some("podkast" | "podcast")) {
                if let Some(l) = p.iter().skip(2).find(|s| pod.is_match(s)) {
                    return Some((l.clone(), false));
                }
            }
            p.iter().rev().find(|s| ep.is_match(s)).map(|s| (s.to_ascii_uppercase(), false))
        }
        "nrk.no" if p.first().map(String::as_str) == Some("video") => {
            let last = p.get(1)?;
            let id = last.strip_prefix("PS*").or_else(|| last.split_once('_').map(|(_, b)| b)).unwrap_or(last);
            (!id.is_empty()).then(|| (id.to_string(), false))
        }
        "psapi.nrk.no" | "v8-psapi.nrk.no" | "v8.psapi.nrk.no" if p.first().map(String::as_str) == Some("mediaelement") => {
            p.get(1).map(|i| (i.clone(), false))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some() || page(url).is_some()
}

/// The asset URL asking for every rendition: no `adap` subset, no bandwidth caps, subtitles off (`s=0`).
fn full_ladder(asset: &str) -> String {
    let Ok(mut u) = url::Url::parse(asset) else { return asset.to_string() };
    let keep: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !matches!(k.as_ref(), "adap" | "bw_low" | "bw_high" | "no_audio_only" | "s"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    u.query_pairs_mut().clear().extend_pairs(keep).append_pair("s", "0");
    u.to_string()
}

fn formats_from(playable: &Value) -> (Vec<Format>, bool) {
    let mut out = Vec::new();
    let mut encrypted = false;
    for a in playable["assets"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]) else { continue };
        if a["encrypted"].as_bool() == Some(true) {
            encrypted = true;
            continue;
        }
        let fmt = jstr(a, &["format"]).unwrap_or_default().to_ascii_lowercase();
        if fmt == "hls" || u.split('?').next().unwrap_or("").ends_with(".m3u8") {
            out.push(Format::hls("hls", &full_ladder(&u)));
        } else if fmt == "mp3" {
            out.push(Format::http("mp3", &u, "mp3").audio_only("mp3"));
        }
    }
    (out, encrypted)
}

async fn api(http: &Http, item: &str, id: &str, live: bool) -> Result<Value> {
    let kind = if live { "channel" } else { "program" };
    match http.get_json(&format!("https://psapi.nrk.no/playback/{item}/{kind}/{id}"), &[("Accept", ACCEPT)]).await {
        Ok(v) => Ok(v),
        Err(e) if e.code == "HTTP_STATUS" => http.get_json(&format!("https://psapi.nrk.no/playback/{item}/{id}"), &[("Accept", ACCEPT)]).await,
        Err(e) => Err(e),
    }
}

/// Pages that list programmes, or point at one without naming its id.
#[derive(Debug, PartialEq)]
enum Page {
    /// `tv.nrk.no/serie/<series>/sesong/<n>/episode/<m>`.
    Episode,
    /// (`tv`/`radio`, `series`/`podcast`, series, season).
    Season(String, String, String, String),
    /// (`tv`/`radio`, `series`/`podcast`, series).
    Series(String, String, String),
    /// `tv.nrk.no/program/episodes/<show>/<n>`: the `data-episode` ids of the page.
    Episodes,
    /// `nrk.no/skole/?...mediaId=<n>`.
    Skole(String),
    /// An `nrk.no` article: the `data-video-id`s of its rich players.
    Article,
}

fn page(url: &str) -> Option<Page> {
    let h = host(url);
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let domain = if h == "radio.nrk.no" { "radio" } else { "tv" };
    let catalog = |k: &str| if matches!(k, "podkast" | "podcast") { "podcast" } else { "series" }.to_string();
    match (h.as_str(), ps.as_slice()) {
        ("tv.nrk.no", ["serie", _, "sesong", s, "episode", e, ..]) if digits(s) && digits(e) => Some(Page::Episode),
        ("tv.nrk.no" | "radio.nrk.no", [k @ ("serie" | "podkast" | "podcast"), serie, "sesong", season, ..]) => {
            Some(Page::Season(domain.into(), catalog(k), serie.to_string(), season.to_string()))
        }
        ("tv.nrk.no" | "radio.nrk.no", [k @ ("serie" | "podkast" | "podcast"), serie, season, ..]) if digits(season) => {
            Some(Page::Season(domain.into(), catalog(k), serie.to_string(), season.to_string()))
        }
        ("tv.nrk.no" | "radio.nrk.no" | "tv.nrksuper.no" | "nrksuper.no", [k @ ("serie" | "podkast" | "podcast"), serie, ..]) => {
            Some(Page::Series(domain.into(), catalog(k), serie.to_string()))
        }
        ("tv.nrk.no", ["program", "episodes" | "Episodes", _, n, ..]) if digits(n) => Some(Page::Episodes),
        ("nrk.no", ["skole"]) => crate::extract::util::query_param(url, "mediaId").filter(|m| digits(m)).map(Page::Skole),
        ("nrk.no", [first, _, ..]) if !matches!(*first, "video" | "skole") => Some(Page::Article),
        _ => None,
    }
}

/// A playback link dx reads for a catalogue id (`PRF` programme ids, or a podcast's `l_<uuid>` episode ids).
fn program_link(id: &str, serie: &str) -> String {
    if id.starts_with("l_") {
        format!("https://radio.nrk.no/podkast/{serie}/{id}")
    } else {
        format!("https://tv.nrk.no/program/{id}")
    }
}

/// The episodes or instalments a catalogue answer embeds, and the link to its next page.
fn catalog_entries(data: &Value, serie: &str) -> (Vec<Entry>, Option<String>) {
    let embedded = if data["_embedded"].is_object() { &data["_embedded"] } else { data };
    let Some(key) = ["episodes", "instalments"].into_iter().find(|k| !embedded[*k].is_null() && embedded[*k] != Value::Array(vec![])) else {
        return (Vec::new(), None);
    };
    let list = embedded[key]["_embedded"][key].as_array().or_else(|| embedded[key].as_array());
    let entries = list
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let id = jstr(e, &["prfId"]).or_else(|| jstr(e, &["episodeId"]))?;
            Some(Entry {
                url: program_link(&id, serie),
                title: jstr(e, &["titles", "title"]),
                duration: jstr(e, &["duration"]).and_then(|d| parse_duration(&d)).or_else(|| e["duration"]["seconds"].as_f64()),
                id: Some(id),
                ..Default::default()
            })
        })
        .collect();
    let next = jstr(data, &["_links", "next", "href"]).or_else(|| jstr(embedded, &[key, "_links", "next", "href"]));
    (entries, next)
}

async fn catalog(http: &Http, path: &str) -> Result<Value> {
    let u = if path.starts_with("http") { path.to_string() } else { format!("https://psapi.nrk.no/{}", path.trim_start_matches('/')) };
    http.get_json(&u, &[("Accept", ACCEPT)]).await
}

/// Every entry of a catalogue answer, following its pages.
async fn all_entries(http: &Http, first: Value, serie: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut data = first;
    for _ in 0..200 {
        let (e, next) = catalog_entries(&data, serie);
        out.extend(e);
        let Some(next) = next else { break };
        match catalog(http, &next).await {
            Ok(d) => data = d,
            Err(_) => break,
        }
    }
    out
}

async fn extract_page(http: &Http, url: &str, kind: Page) -> Result<Extracted> {
    let playlist = |id: String, title: Option<String>, entries: Vec<Entry>| {
        Ok(Extracted::Playlist(Playlist {
            title: title.unwrap_or_else(|| id.clone()),
            id,
            extractor: "nrk".into(),
            webpage_url: url.to_string(),
            entries,
            ..Default::default()
        }))
    };
    match kind {
        Page::Episode => {
            let (final_url, html) = http.get_text(url, &[]).await?;
            let id = ids(&final_url).map(|(i, _)| i).or_else(|| {
                let pd = crate::extract::util::json_after_re(&html, &Regex::new(r#"<script\b[^>]+\bid="pageData"[^>]*>"#).unwrap())?;
                jstr(&pd, &["initialState", "selectedEpisodePrfId"])
            });
            let id = id.ok_or_else(|| ExtractError::unavailable("NRK: no programme id on this episode page"))?;
            extract_id(http, &format!("https://tv.nrk.no/program/{id}"), &id, false).await
        }
        Page::Season(domain, cat, serie, season) => {
            let data = catalog(http, &format!("{domain}/catalog/{cat}/{serie}/seasons/{season}?pageSize=50")).await?;
            let title = jstr(&data, &["titles", "title"]);
            let entries = all_entries(http, data, &serie).await;
            playlist(format!("{serie}/{season}"), title, entries)
        }
        Page::Series(domain, cat, serie) => {
            let size = if domain == "radio" { "pageSize" } else { "embeddedInstalmentsPageSize" };
            let data = catalog(http, &format!("{domain}/catalog/{cat}/{serie}?{size}=50")).await?;
            let kind_key = jstr(&data, &["type"]).or_else(|| jstr(&data, &["seriesType"])).unwrap_or_default();
            let title = jstr(&data, &["titles", "title"]).or_else(|| jstr(&data, &[&kind_key, "titles", "title"]));
            let mut entries = all_entries(http, data.clone(), &serie).await;
            let embedded = &data["_embedded"];
            let linked = data["_links"]["seasons"].as_array().cloned().unwrap_or_default();
            let embedded_seasons = embedded["seasons"].as_array().cloned().unwrap_or_default();
            if linked.len() > embedded_seasons.len() {
                for s in &linked {
                    let Some(href) = jstr(s, &["href"]) else { continue };
                    if let Ok(d) = catalog(http, &href).await {
                        entries.extend(all_entries(http, d, &serie).await);
                    }
                }
            } else {
                for s in embedded_seasons {
                    entries.extend(all_entries(http, s, &serie).await);
                }
            }
            if embedded["extraMaterial"].is_object() {
                entries.extend(all_entries(http, embedded["extraMaterial"].clone(), &serie).await);
            }
            playlist(serie, title, entries)
        }
        Page::Episodes | Page::Article => {
            let (final_url, html) = http.get_text(url, &[]).await?;
            let re = if kind == Page::Episodes {
                Regex::new(r#"data-episode=["']([a-zA-Z]{4}\d{8})"#).unwrap()
            } else {
                Regex::new(r#"class="[^"]*\brich\b[^"]*"[^>]+data-video-id="([^"]+)""#).unwrap()
            };
            let mut entries: Vec<Entry> = Vec::new();
            for c in re.captures_iter(&html) {
                let id = c[1].to_string();
                if !entries.iter().any(|e| e.id.as_deref() == Some(id.as_str())) {
                    let link = if kind == Page::Episodes { format!("https://tv.nrk.no/program/{id}") } else { format!("https://www.nrk.no/video/PS*{id}") };
                    entries.push(Entry { url: link, id: Some(id), ..Default::default() });
                }
            }
            if entries.is_empty() {
                return Err(ExtractError::unavailable("NRK: no video on this page"));
            }
            let title = if kind == Page::Episodes {
                crate::extract::util::html_title(&html)
            } else {
                crate::extract::util::meta(&html, &["og:title"])
            };
            let id = path_parts(&final_url).pop().unwrap_or_default();
            playlist(id, title, entries)
        }
        Page::Skole(media) => {
            let v = http.get_json(&format!("https://nrkno-skole-prod.kube.nrk.no/skole/api/media/{media}"), &[]).await?;
            let ps = jstr(&v, &["psId"]).ok_or_else(|| ExtractError::unavailable("NRK Skole: no programme for this media"))?;
            extract_id(http, url, &ps, false).await
        }
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((id, live)) = ids(url) {
        return extract_id(http, url, &id, live).await;
    }
    let kind = page(url).ok_or_else(|| ExtractError::unsupported(url))?;
    extract_page(http, url, kind).await
}

async fn extract_id(http: &Http, url: &str, id: &str, live: bool) -> Result<Extracted> {
    let id = id.to_string();
    let manifest = api(http, "manifest", &id, live).await?;
    if jstr(&manifest, &["playability"]).as_deref() == Some("nonPlayable") {
        let np = &manifest["nonPlayable"];
        let kind = jstr(np, &["messageType"]).unwrap_or_default();
        if kind.to_ascii_lowercase().contains("isgeoblocked") || np["usageRights"]["isGeoBlocked"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "NRK: this programme plays only in Norway (try --proxy)"));
        }
        let msg = jstr(np, &["endUserMessage"]).unwrap_or(kind);
        return Err(ExtractError::unavailable(format!("NRK: {msg}")));
    }
    let playable = &manifest["playable"];
    let (formats, encrypted) = formats_from(playable);
    if formats.is_empty() {
        return Err(if encrypted { ExtractError::drm("NRK") } else { ExtractError::unavailable("NRK: no streams for this programme") });
    }
    let id = jstr(&manifest, &["id"]).unwrap_or(id);
    let meta = api(http, "metadata", &id, live).await.unwrap_or(Value::Null);
    let pre = &meta["preplay"];
    let mut title = jstr(pre, &["titles", "title"]).unwrap_or(id.clone());
    if let Some(sub) = jstr(pre, &["titles", "subtitle"]) {
        title = format!("{title} - {sub}");
    }
    let mut subtitles: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    for s in playable["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["webVtt"]) else { continue };
        let mut key = jstr(s, &["language"]).unwrap_or_else(|| "nb".into());
        if let Some(t) = jstr(s, &["type"]) {
            key = format!("{key}-{t}");
        }
        subtitles.entry(key).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(s, &["label"]) });
    }
    let thumbnails: Vec<Thumbnail> = pre["poster"]["images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some(Thumbnail {
                url: jstr(i, &["url"])?,
                width: i["pixelWidth"].as_u64().map(|n| n as u32),
                height: i["pixelHeight"].as_u64().map(|n| n as u32),
            })
        })
        .collect();
    let age = match jstr(&meta, &["legalAge", "body", "rating", "code"]).as_deref() {
        Some("A") => Some(0),
        Some(c) => c.parse().ok(),
        None => None,
    };
    let ts = jstr(&manifest, &["availability", "onDemand", "from"]).and_then(|s| unix_from_iso(&s));
    let duration = jstr(playable, &["duration"]).or_else(|| jstr(&meta, &["duration"])).and_then(|d| parse_duration(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "nrk".into(),
        webpage_url: url.to_string(),
        description: jstr(pre, &["description"]).map(|d| d.replace('\r', "\n")),
        duration,
        timestamp: if live { None } else { ts },
        upload_date: if live { None } else { ts.map(date_from_unix) },
        is_live: Some(live),
        age_limit: age,
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_ladder() {
        assert_eq!(ids("https://tv.nrk.no/program/MDDP12000117"), Some(("MDDP12000117".into(), false)));
        assert_eq!(ids("https://tv.nrk.no/serie/the-summer/sesong/1/episode/KMNO10070626"), Some(("KMNO10070626".into(), false)));
        assert_eq!(ids("https://tv.nrk.no/direkte/nrk1"), Some(("nrk1".into(), true)));
        assert_eq!(ids("https://www.nrk.no/video/PS*150533"), Some(("150533".into(), false)));
        assert_eq!(ids("https://tv.nrk.no/"), None);
        assert_eq!(
            ids("https://radio.nrk.no/podkast/ulrikkes_univers/sesong/1/l_96f4f1b0-de54-4e6a-b4f1-b0de54fe6af8"),
            Some(("l_96f4f1b0-de54-4e6a-b4f1-b0de54fe6af8".into(), false))
        );
    }

    #[test]
    fn catalogue_pages() {
        assert_eq!(page("https://tv.nrk.no/serie/hellums-kro/sesong/1/episode/2"), Some(Page::Episode));
        assert_eq!(page("https://tv.nrk.no/serie/backstage/sesong/1"), Some(Page::Season("tv".into(), "series".into(), "backstage".into(), "1".into())));
        assert_eq!(page("https://tv.nrk.no/serie/lindmo/2016"), Some(Page::Season("tv".into(), "series".into(), "lindmo".into(), "2016".into())));
        assert_eq!(
            page("https://radio.nrk.no/podkast/hele_historien/sesong/diagnose-kverulant"),
            Some(Page::Season("radio".into(), "podcast".into(), "hele_historien".into(), "diagnose-kverulant".into()))
        );
        assert_eq!(page("https://tv.nrk.no/serie/groenn-glede"), Some(Page::Series("tv".into(), "series".into(), "groenn-glede".into())));
        assert_eq!(page("https://nrksuper.no/serie/labyrint"), Some(Page::Series("tv".into(), "series".into(), "labyrint".into())));
        assert_eq!(page("https://radio.nrk.no/podkast/ulrikkes_univers"), Some(Page::Series("radio".into(), "podcast".into(), "ulrikkes_univers".into())));
        assert_eq!(page("https://tv.nrk.no/program/episodes/nytt-paa-nytt/69031"), Some(Page::Episodes));
        assert_eq!(page("https://www.nrk.no/skole/?page=search&q=&mediaId=14099"), Some(Page::Skole("14099".into())));
        assert_eq!(page("http://www.nrk.no/troms/gjenopplev-den-historiske-solformorkelsen-1.12270763"), Some(Page::Article));
        assert_eq!(page("https://www.nrk.no/video/PS*150533"), None);
        assert!(matches("https://tv.nrk.no/serie/backstage"));
        let season = serde_json::json!({"_embedded": {"episodes": [{"prfId": "MSUI14000816", "titles": {"title": "8. episode"}, "duration": "PT25M"}]},
            "_links": {"next": {"href": "/tv/catalog/series/backstage/seasons/1?page=2"}}});
        let (e, next) = catalog_entries(&season, "backstage");
        assert_eq!((e[0].url.as_str(), e[0].duration), ("https://tv.nrk.no/program/MSUI14000816", Some(1500.0)));
        assert_eq!(next.as_deref(), Some("/tv/catalog/series/backstage/seasons/1?page=2"));
        let pod = serde_json::json!({"_embedded": {"episodes": {"_embedded": {"episodes": [{"episodeId": "l_96f4f1b0-de54-4e6a-b4f1-b0de54fe6af8"}]}}}});
        assert_eq!(catalog_entries(&pod, "ulrikkes_univers").0[0].url, "https://radio.nrk.no/podkast/ulrikkes_univers/l_96f4f1b0-de54-4e6a-b4f1-b0de54fe6af8");
        assert_eq!(
            full_ladder("https://nrk-od-world-67.akamaized.net/open/ps/x/a.smil/cmaf.m3u8?adap=large_h265&bw_low=10"),
            "https://nrk-od-world-67.akamaized.net/open/ps/x/a.smil/cmaf.m3u8?s=0"
        );
    }
}
