//! Radio France (`radiofrance.fr`: France Culture, France Inter, franceinfo, France Musique, FIP, Mouv'): podcast
//! episodes (the JSON-LD `AudioObject`), podcast and personality pages (their JSON-LD `ItemList`, page by page with
//! `?p=<n>`, since the `api/v2.1` listing yt-dlp used is gone), the daily programme grid, the live stations (the
//! station's `api/live` answer, or a web radio's page data) and the old `maison.radiofrance.fr/radiovisions` pages.

use crate::extract::util::{find_objects_with, host, html_title, html_unescape, jstr, json_ld, meta, parse_duration, path_parts, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const STATIONS: &[&str] = &["franceculture", "franceinfo", "franceinter", "francemusique", "fip", "mouv"];

#[derive(Debug, PartialEq)]
enum Kind {
    /// `maison.radiofrance.fr/radiovisions/<id>`.
    Radiovisions(String),
    /// A podcast episode: (id, display id).
    Episode(String, String),
    /// A live station, and the web radio (`radio-<name>`) if any.
    Live(String, Option<String>),
    /// A podcast page.
    Podcast(String),
    /// A personality page (`/personnes/<id>`).
    Profile(String),
    /// A station's programme grid.
    Schedule(String),
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    if h == "maison.radiofrance.fr" {
        return match s.as_slice() {
            ["radiovisions", rest @ ..] if !rest.is_empty() => Some(Kind::Radiovisions(rest.join("/"))),
            _ => None,
        };
    }
    if h != "radiofrance.fr" {
        return None;
    }
    let station = |x: &str| STATIONS.contains(&x);
    match s.as_slice() {
        ["personnes", id, ..] => Some(Kind::Profile(id.to_string())),
        [st] if station(st) => Some(Kind::Live(st.to_string(), None)),
        [st, radio] if station(st) && radio.starts_with("radio-") => Some(Kind::Live(st.to_string(), Some(radio.to_string()))),
        [st, "grille-programmes", ..] if station(st) => Some(Kind::Schedule(st.to_string())),
        [st, "podcasts", rest @ ..] if station(st) && !rest.is_empty() => {
            let last = *rest.last()?;
            // An episode ends with `-<at least 6 digits>`.
            if let Some((slug, id)) = last.rsplit_once('-') {
                if id.len() >= 6 && id.chars().all(|c| c.is_ascii_digit()) && !slug.is_empty() {
                    return Some(Kind::Episode(id.to_string(), last.to_string()));
                }
            }
            (rest.len() == 1).then(|| Kind::Podcast(rest[0].to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// An ISO 8601 duration such as `P0Y0M0DT0H45M50S` (with years and months, which `parse_duration` doesn't read).
fn iso_duration(s: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^P(?:\d+Y)?(?:\d+M)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:([\d.]+)S)?)?$").unwrap());
    let c = re.captures(s.trim())?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
    let d = n(1) * 86400.0 + n(2) * 3600.0 + n(3) * 60.0 + n(4);
    (d > 0.0).then_some(d)
}

fn first_capture(html: &str, re: &Regex) -> Option<String> {
    re.captures(html).map(|c| html_unescape(c[1].trim())).filter(|s| !s.is_empty())
}

/// The episode's `AudioObject` from the JSON-LD.
fn audio_object(html: &str) -> Option<Value> {
    for v in json_ld(html) {
        let mut found = Vec::new();
        find_objects_with(&v, "contentUrl", &mut found);
        if let Some(o) = found.into_iter().find(|o| jstr(o, &["@type"]).as_deref() == Some("AudioObject")) {
            return Some(o.clone());
        }
    }
    None
}

async fn episode(http: &Http, url: &str, id: &str, display_id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let audio = audio_object(&html).ok_or_else(|| ExtractError::unavailable("Radio France: no audio on this page (not yet broadcast, or removed)"))?;
    let src = jstr(&audio, &["contentUrl"]).ok_or_else(|| ExtractError::unavailable("Radio France: no audio file"))?;
    let enc = jstr(&audio, &["encodingFormat"]).unwrap_or_default();
    let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "mp3".into());
    let mut f = Format::http("http", &src, &ext);
    if enc == "mp3" || enc.contains("mpeg") || ext == "mp3" {
        f = f.audio_only("mp3");
    }
    static H1: OnceLock<Regex> = OnceLock::new();
    static AUTHOR: OnceLock<Regex> = OnceLock::new();
    static DATE: OnceLock<Regex> = OnceLock::new();
    let title = first_capture(&html, H1.get_or_init(|| Regex::new(r#"(?s)<h1[^>]*itemprop="[^"]*name[^"]*"[^>]*>(.+?)</h1>"#).unwrap()))
        .map(|t| Regex::new(r"<[^>]+>").unwrap().replace_all(&t, "").trim().to_string())
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| display_id.to_string());
    let date = first_capture(&html, DATE.get_or_init(|| Regex::new(r#""datePublished"\s*:\s*"([^"]+)"#).unwrap()));
    let thumb = meta(&html, &["og:image"]);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "FranceCulture".into(),
        webpage_url: page_url,
        description: meta(&html, &["description"]),
        uploader: first_capture(&html, AUTHOR.get_or_init(|| Regex::new(r#"(?s)<span class="author">(.*?)</span>"#).unwrap())),
        duration: jstr(&audio, &["duration"]).and_then(|d| iso_duration(&d).or_else(|| parse_duration(&d))),
        upload_date: date.as_deref().and_then(crate::extract::util::date_from_iso),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![f],
        ..Default::default()
    }))
}

/// The links of the page's JSON-LD `ItemList`.
fn item_list(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for v in json_ld(html) {
        if jstr(&v, &["@type"]).as_deref() != Some("ItemList") {
            continue;
        }
        for it in v["itemListElement"].as_array().into_iter().flatten() {
            if let Some(u) = jstr(it, &["url"]).or_else(|| jstr(it, &["item", "@id"])).or_else(|| jstr(it, &["item", "url"])) {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        }
    }
    out
}

/// A podcast or personality page's episodes, following `?p=<n>` until a page adds nothing new.
async fn listing(http: &Http, url: &str, id: &str, extractor: &str) -> Result<Extracted> {
    let base = url.split(['?', '#']).next().unwrap_or(url).to_string();
    let (page_url, html) = http.get_text(&base, &[]).await?;
    let title = meta(&html, &["og:title"])
        .or_else(|| html_title(&html))
        .map(|t| t.split(" : ").next().unwrap_or(&t).split(" | ").next().unwrap_or(&t).trim().to_string())
        .unwrap_or_else(|| id.to_string());
    let mut links = item_list(&html);
    for n in 2..=200 {
        if !html.contains(&format!("?p={n}")) && n == 2 {
            break;
        }
        let Ok((_, page)) = http.get_text(&format!("{base}?p={n}"), &[]).await else { break };
        let before = links.len();
        for l in item_list(&page) {
            if !links.contains(&l) {
                links.push(l);
            }
        }
        if links.len() == before {
            break;
        }
    }
    let entries = links.into_iter().map(|u| Entry { url: url_join("https://www.radiofrance.fr/", &u), ..Default::default() }).collect();
    Ok(Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: extractor.into(), webpage_url: page_url, uploader: None, entries }))
}

/// The episode links of a programme grid page.
fn schedule_links(html: &str, station: &str) -> Vec<String> {
    let re = Regex::new(&format!(r#"href="(/{station}/podcasts/[\w-]+/[\w-]+-\d{{6,}})""#)).unwrap();
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(html) {
        let u = format!("https://www.radiofrance.fr{}", &c[1]);
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

/// A station's `api/live` answer (or a web radio's page data) as formats and a title.
fn live_formats(v: &Value) -> (Vec<Format>, Option<String>) {
    let mut formats = Vec::new();
    for root in [&v["now"], v] {
        for s in root["media"]["sources"].as_array().into_iter().flatten() {
            let Some(u) = jstr(s, &["url"]) else { continue };
            if formats.iter().any(|f: &Format| f.url == u) {
                continue;
            }
            if jstr(s, &["format"]).as_deref() == Some("hls") {
                formats.push(Format::hls("hls", &u));
            } else {
                let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "aac".into());
                let mut f = Format::http(&format!("{}-{}", jstr(s, &["format"]).unwrap_or_else(|| ext.clone()), formats.len()), &u, &ext).audio_only(&ext);
                f.abr = s["bitrate"].as_f64();
                formats.push(f);
            }
        }
    }
    let title = jstr(v, &["visual", "legend"]).or_else(|| {
        let parts: Vec<String> = [jstr(v, &["now", "firstLine", "title"]), jstr(v, &["now", "secondLine", "title"])].into_iter().flatten().collect();
        (!parts.is_empty()).then(|| parts.join(" - "))
    });
    (formats, title)
}

/// The page's `const data = [...]` (SvelteKit) entry holding `key`.
fn page_data(html: &str, key: &str) -> Option<Value> {
    let d = crate::extract::util::json_after(html, "const data =")?;
    d.as_array()?.iter().find_map(|n| n["data"][key].as_object().map(|o| Value::Object(o.clone())))
}

async fn live(http: &Http, url: &str, station: &str, radio: Option<&str>) -> Result<Extracted> {
    let data = match radio {
        Some(_) => {
            let (_, html) = http.get_text(url, &[]).await?;
            page_data(&html, "webRadioData")
        }
        None => http.get_json(&format!("https://www.radiofrance.fr/{station}/api/live"), &[]).await.ok(),
    };
    let (formats, title) = data.as_ref().map(live_formats).unwrap_or_default();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Radio France: the site no longer publishes this station's stream list where dx (and yt-dlp) read it"));
    }
    let id = [Some(station.to_string()), radio.map(str::to_string)].into_iter().flatten().collect::<Vec<_>>().join("-");
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: title.unwrap_or(id),
        extractor: "RadioFranceLive".into(),
        webpage_url: url.to_string(),
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

async fn radiovisions(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    static SRC: OnceLock<Regex> = OnceLock::new();
    static PAIR: OnceLock<Regex> = OnceLock::new();
    let src = first_capture(&html, SRC.get_or_init(|| Regex::new(r#"class="jp-jplayer[^"]*" data-source="([^"]+)">"#).unwrap()))
        .ok_or_else(|| ExtractError::unavailable("Radio France: no audio on this page"))?;
    let formats: Vec<Format> = PAIR
        .get_or_init(|| Regex::new(r"([a-z0-9]+)\s*:\s*'([^']+)'").unwrap())
        .captures_iter(&src)
        .enumerate()
        .map(|(i, c)| {
            let ext = crate::extract::util::url_ext(&c[2]).unwrap_or_else(|| c[1].to_string());
            let mut f = Format::http(&c[1], &c[2], &ext).audio_only(&ext);
            f.preference = Some(i as i32);
            f
        })
        .collect();
    static H1: OnceLock<Regex> = OnceLock::new();
    static DESC: OnceLock<Regex> = OnceLock::new();
    static CREDIT: OnceLock<Regex> = OnceLock::new();
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: first_capture(&html, H1.get_or_init(|| Regex::new(r"(?s)<h1>(.*?)</h1>").unwrap())).unwrap_or_else(|| id.to_string()),
        extractor: "radiofrance".into(),
        webpage_url: page_url,
        description: first_capture(&html, DESC.get_or_init(|| Regex::new(r#"(?s)<div class="bloc_page_wrapper"><div class="text">(.*?)</div>"#).unwrap())),
        uploader: first_capture(&html, CREDIT.get_or_init(|| Regex::new(r#"<div class="credit">&nbsp;&nbsp;&copy;&nbsp;(.*?)</div>"#).unwrap())),
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Radiovisions(id) => radiovisions(http, url, &id).await,
        Kind::Episode(id, display) => episode(http, url, &id, &display).await,
        Kind::Live(station, radio) => live(http, url, &station, radio.as_deref()).await,
        Kind::Podcast(id) => listing(http, url, &id, "RadioFrancePodcast").await,
        Kind::Profile(id) => listing(http, url, &id, "RadioFranceProfile").await,
        Kind::Schedule(station) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let date = crate::extract::util::query_param(url, "date").map(|d| d.split('-').rev().collect::<String>());
            let id = [Some(station.clone()), Some("program".into()), date].into_iter().flatten().collect::<Vec<_>>().join("-");
            let entries = schedule_links(&html, &station).into_iter().map(|u| Entry { url: u, ..Default::default() }).collect();
            Ok(Extracted::Playlist(Playlist { id: id.clone(), title: id, extractor: "RadioFranceProgramSchedule".into(), webpage_url: page_url, uploader: None, entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(
            kind("https://www.radiofrance.fr/franceculture/podcasts/science-en-questions/la-physique-d-einstein-aiderait-elle-a-comprendre-le-cerveau-8440487"),
            Some(Kind::Episode("8440487".into(), "la-physique-d-einstein-aiderait-elle-a-comprendre-le-cerveau-8440487".into()))
        );
        assert_eq!(
            kind("https://www.radiofrance.fr/franceinfo/podcasts/le-billet-sciences/sante-bientot-un-vaccin-contre-l-asthme-allergique-3057200"),
            Some(Kind::Episode("3057200".into(), "sante-bientot-un-vaccin-contre-l-asthme-allergique-3057200".into()))
        );
        assert_eq!(kind("https://www.radiofrance.fr/franceinter/"), Some(Kind::Live("franceinter".into(), None)));
        assert_eq!(kind("https://www.radiofrance.fr/mouv/radio-musique-kids-family"), Some(Kind::Live("mouv".into(), Some("radio-musique-kids-family".into()))));
        assert_eq!(kind("https://www.radiofrance.fr/franceinfo/podcasts/le-billet-vert"), Some(Kind::Podcast("le-billet-vert".into())));
        assert_eq!(kind("https://www.radiofrance.fr/personnes/thomas-pesquet?p=3"), Some(Kind::Profile("thomas-pesquet".into())));
        assert_eq!(kind("https://www.radiofrance.fr/franceinter/grille-programmes?date=17-02-2023"), Some(Kind::Schedule("franceinter".into())));
        assert_eq!(kind("http://maison.radiofrance.fr/radiovisions/one-one"), Some(Kind::Radiovisions("one-one".into())));
        assert_eq!(kind("https://www.radiofrance.fr/franceculture/podcasts"), None);
        assert_eq!(kind("https://www.radiofrance.fr/other/podcasts/x"), None);
    }

    #[test]
    fn pages() {
        let html = r#"<script type="application/ld+json">{"@type":"WebPage","mainEntity":{"@type":"RadioEpisode","mainEntity":{"@type":"AudioObject","contentUrl":"https://media.radiofrance-podcast.net/a.mp3","duration":"P0Y0M0DT0H45M50S","encodingFormat":"audio/mpeg"}}}</script>"#;
        let a = audio_object(html).unwrap();
        assert_eq!(jstr(&a, &["contentUrl"]).as_deref(), Some("https://media.radiofrance-podcast.net/a.mp3"));
        let html = r#"<script type="application/ld+json">{"@type":"ItemList","itemListElement":[{"@type":"ListItem","position":1,"url":"https://www.radiofrance.fr/franceculture/podcasts/x/y-3440781"}]}</script>"#;
        assert_eq!(item_list(html), vec!["https://www.radiofrance.fr/franceculture/podcasts/x/y-3440781".to_string()]);
        let html = r#"<a href="/franceculture/podcasts/le-cours-de-l-histoire/travailleurs-immigres-2098497">"#;
        assert_eq!(schedule_links(html, "franceculture"), vec!["https://www.radiofrance.fr/franceculture/podcasts/le-cours-de-l-histoire/travailleurs-immigres-2098497".to_string()]);
        let live = json!({"now":{"firstLine":{"title":"France Culture"},"secondLine":{"title":"Les Matins"},"media":{"sources":[{"url":"https://icecast/fc.aac","format":"aac","bitrate":192},{"url":"https://x/fc.m3u8","format":"hls"}]}}});
        let (f, t) = live_formats(&live);
        assert_eq!((f.len(), t.as_deref()), (2, Some("France Culture - Les Matins")));
        assert_eq!(f[0].abr, Some(192.0));
        assert_eq!(iso_duration("P0Y0M0DT0H45M50S"), Some(2750.0));
    }
}
