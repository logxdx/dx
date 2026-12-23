//! RAI: RaiPlay videos (`raiplay.it/video/.../<slug>-<uuid>.html`) and live channels (`raiplay.it/dirette/<ch>`), and
//! the players on `rainews.it` and `raicultura.it` video pages. Every one goes through RAI's "relinker", which hands
//! out the HLS playlist (signed for a few minutes) and, when the programme allows it, MP4 files of each quality in that
//! playlist. Italy-only programmes answer GEO_BLOCKED from elsewhere; DRM'd ones DRM_PROTECTED. Also RaiPlay
//! programme pages (`raiplay.it/programmi/<id>[/<season>]`), RaiPlaySound (episodes, live stations, programmes,
//! playlists, audiobooks), the old `*.rai.it` / `*.rai.tv` media pages and Rai Südtirol's player pages.

use crate::extract::util::{date_from_unix, host, html_unescape, jstr, parse_duration, path_parts, query_param, url_ext, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn uuid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})(?:-[^/]*)?\.(?:html|json)$").unwrap())
}

#[derive(Debug, PartialEq)]
enum Kind {
    /// A RaiPlay item: the URL of its JSON.
    Play(String),
    /// A rainews.it / raicultura.it page with a `<rai*-player data='...'>` player.
    Page,
    /// A RaiPlay programme (`raiplay.it/programmi/<id>`): its base URL, id and the season/section path, if any.
    PlayPlaylist(String, String, Option<String>),
    /// A RaiPlaySound episode or live station: the URL of its JSON.
    Sound(String),
    /// A RaiPlaySound programme, playlist or audiobook: its base URL, id and the section path, if any.
    SoundPlaylist(String, String, Option<String>),
    /// An old `*.rai.it` / `*.rai.tv` media page: the content id.
    Old(String),
    /// A Rai Südtirol (`raisudtirol.rai.it`, `raibz.rai.it`) player page: the media id.
    Sudtirol(String),
}

/// `/programmi/<id>[/<extra>]` paths: (base URL, id, extra).
fn programme(origin: &str, p: &[String]) -> Option<(String, String, Option<String>)> {
    let id = p.get(1)?.clone();
    let extra = (p.len() > 2).then(|| p[2..].join("/"));
    Some((format!("{origin}/{}/{id}", p[0]), id, extra))
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let path = url::Url::parse(url).ok()?.path().to_string();
    let p = path_parts(url);
    match h.as_str() {
        "raiplay.it" => {
            if p.first().map(String::as_str) == Some("dirette") && p.len() == 2 {
                let ch = p[1].trim_end_matches(".html").trim_end_matches(".json");
                return Some(Kind::Play(format!("https://www.raiplay.it/dirette/{ch}.json")));
            }
            if p.first().map(String::as_str) == Some("programmi") {
                let (base, id, extra) = programme("https://www.raiplay.it", &p)?;
                return Some(Kind::PlayPlaylist(base, id, extra));
            }
            uuid_re().is_match(&path).then(|| {
                let base = path.trim_end_matches(".html").trim_end_matches(".json");
                Kind::Play(format!("https://www.raiplay.it{base}.json"))
            })
        }
        "raiplaysound.it" => {
            if matches!(p.first().map(String::as_str), Some("programmi" | "playlist" | "audiolibri")) {
                let (base, id, extra) = programme("https://www.raiplaysound.it", &p)?;
                return Some(Kind::SoundPlaylist(base, id, extra));
            }
            if uuid_re().is_match(&path) || uuid_re().is_match(&path.to_ascii_lowercase()) {
                let lower = path.to_ascii_lowercase();
                let cut = if lower.ends_with(".html") || lower.ends_with(".json") { path.len() - 5 } else { path.len() };
                return Some(Kind::Sound(format!("https://www.raiplaysound.it{}.json", &path[..cut])));
            }
            // A live station: one path segment, no query.
            (p.len() == 1 && !path.ends_with('/') && url::Url::parse(url).ok()?.query().is_none())
                .then(|| Kind::Sound(format!("https://www.raiplaysound.it/{}.json", p[0])))
        }
        "rainews.it" | "raicultura.it" if !path.starts_with("/articoli") && uuid_re().is_match(&path) => Some(Kind::Page),
        "raisudtirol.rai.it" | "raibz.rai.it" => {
            let m = query_param(url, "media")?;
            let id: String = m.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            (!id.is_empty()).then_some(Kind::Sudtirol(id))
        }
        _ if (h == "rai.it" || h == "rai.tv" || h.ends_with(".rai.it") || h.ends_with(".rai.tv")) && path.ends_with(".html") => {
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r".+?-([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})(?:-.+?)?\.html$").unwrap());
            re.captures(&path).map(|c| Kind::Old(c[1].to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// What the relinker answered: the stream URL, live flag, duration and whether it refused for DRM or geo reasons.
struct Relinked {
    url: Option<String>,
    is_live: bool,
    duration: Option<f64>,
    drm: bool,
    geo: bool,
    bitrate: Option<f64>,
}

fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?s)<{tag}(?:\s+type="content")?\s*>\s*(?:<!\[CDATA\[(.*?)\]\]>|([^<]*))\s*</{tag}>"#)).ok()?;
    let c = re.captures(xml)?;
    let v = c.get(1).or(c.get(2))?.as_str().trim().to_string();
    (!v.is_empty()).then_some(v)
}

fn parse_relinker(xml: &str) -> Relinked {
    let content = Regex::new(r#"(?s)<url\s+type="content"\s*>\s*(?:<!\[CDATA\[(.*?)\]\]>|([^<]*))\s*</url>"#)
        .unwrap()
        .captures(xml)
        .and_then(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().trim().to_string()))
        .filter(|s| !s.is_empty());
    let geo_url = content.as_deref().is_some_and(|u| u.contains("/video_no_available.mp4"));
    Relinked {
        is_live: xml_text(xml, "is_live").as_deref() == Some("Y"),
        duration: xml_text(xml, "duration").and_then(|d| parse_duration(&d)),
        drm: xml_text(xml, "license_url").is_some_and(|l| l != "{}"),
        geo: geo_url || (content.is_none() && xml_text(xml, "geoprotection").as_deref() == Some("Y")),
        bitrate: xml_text(xml, "bitrate").and_then(|b| b.parse().ok()).filter(|b: &f64| *b > 0.0),
        url: content.filter(|_| !geo_url),
    }
}

/// yt-dlp's table of RAI's MP4 renditions: bitrate (kbit/s) → (width, height).
fn quality_size(tbr: u32) -> Option<(u32, u32)> {
    Some(match tbr {
        250 => (352, 198),
        400 | 600 | 700 => (512, 288),
        800 => (700, 394),
        1200 => (736, 414),
        1500 => (920, 518),
        1800 => (1024, 576),
        2400 => (1280, 720),
        3200 | 3600 => (1440, 810),
        5000 | 10000 => (1920, 1080),
        _ => return None,
    })
}

/// The qualities a `.../<id>_,1800,2400/playlist.m3u8` (or `.csmil`) playlist has, as bitrates.
fn playlist_qualities(manifest: &str) -> Vec<u32> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/\w+_([\d,]+)(?:\.mp4)?(?:\.csmil)?/playlist\.m3u8").unwrap());
    re.captures(manifest)
        .map(|c| c[1].split(',').filter_map(|q| q.parse().ok()).collect())
        .unwrap_or_default()
}

/// Formats for the relinker at `relinker`: the HLS playlist and, when RAI allows downloads, its MP4 renditions.
async fn relinker_formats(http: &Http, relinker: &str) -> Result<(Vec<Format>, Relinked)> {
    let sep = if relinker.contains('?') { '&' } else { '?' };
    let (_, xml) = http.get_text(&format!("{relinker}{sep}output=64"), &[]).await?;
    let r = parse_relinker(&xml);
    if r.drm {
        return Err(ExtractError::drm("RAI"));
    }
    if r.geo {
        return Err(ExtractError::new("GEO_BLOCKED", "RAI: this programme plays only in Italy (try --proxy)"));
    }
    let Some(media) = r.url.clone() else {
        return Err(ExtractError::unavailable("RAI: the relinker returned no stream"));
    };
    let mut formats = Vec::new();
    let ext = url_ext(&media).unwrap_or_default();
    if ext == "mp3" {
        formats.push(Format::http("https-mp3", &media, "mp3").audio_only("mp3"));
    } else if ext == "m3u8" || media.contains("format=m3u8") {
        formats.push(Format::hls("hls", &media));
        if !r.is_live {
            // MP4 downloads of the same renditions, when the programme has them.
            let probe = format!("{relinker}&overrideUserAgentRule=mp4-*");
            if http.probe(&probe, &[("Range", "bytes=0-0")]).await.is_ok() {
                for q in playlist_qualities(&media) {
                    let tbr = if q > 300 { q / 100 * 100 } else { 250 };
                    // The relinker redirects each request to one of several CDN hosts; the file's own address keeps
                    // a ranged download on one copy.
                    let via = format!("{relinker}&overrideUserAgentRule=mp4-{q}");
                    let Ok((file, _, _)) = http.probe(&via, &[("Range", "bytes=0-0")]).await else { continue };
                    let mut f = Format::http(&format!("https-{tbr}"), &file, "mp4");
                    f.tbr = Some(tbr as f64);
                    if let Some((w, h)) = quality_size(tbr) {
                        f.width = Some(w);
                        f.height = Some(h);
                    }
                    f.vcodec = Some("avc1".into());
                    f.acodec = Some("mp4a".into());
                    formats.push(f);
                }
            }
        }
    } else if ext == "mp4" {
        let mut f = Format::http(&format!("https{}", r.bitrate.map(|b| format!("-{b}")).unwrap_or_default()), &media, "mp4");
        f.tbr = r.bitrate;
        formats.push(f);
    } else {
        return Err(ExtractError::parse(format!("RAI: unknown stream type at {media}")));
    }
    Ok((formats, r))
}

fn subtitles_from(base: &str, video: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut list: Vec<Value> = video["subtitlesArray"].as_array().or(video["subtitleList"].as_array()).cloned().unwrap_or_default();
    for k in ["subtitles", "subtitlesUrl"] {
        if let Some(u) = jstr(video, &[k]) {
            list.push(serde_json::json!({"url": u}));
        }
    }
    for s in list {
        let Some(u) = jstr(&s, &["url"]) else { continue };
        let u = url_join(base, &u);
        let lang = jstr(&s, &["language"]).unwrap_or_else(|| "it".into());
        let ext = url_ext(&u).unwrap_or_else(|| "srt".into());
        let e = out.entry(lang).or_default();
        if ext == "stl" {
            // RAI publishes an SRT next to each STL file.
            e.push(Subtitle { url: format!("{}srt", &u[..u.len() - 3]), ext: "srt".into(), name: None });
        }
        e.push(Subtitle { url: u, ext, name: None });
    }
    out
}

/// `18-12-2026` and `09:59` (Italian time, taken as UTC+1) as a Unix time.
fn rai_time(date: &str, time: &str) -> Option<i64> {
    let mut d = date.split('-');
    let (dd, mm, yy) = (d.next()?, d.next()?, d.next()?);
    let t = if time.is_empty() { "00:00" } else { time };
    crate::extract::util::unix_from_iso(&format!("{yy}-{mm}-{dd}T{t}:00+01:00"))
}

/// The page link of a RaiPlay / RaiPlaySound `path_id` (which points to the item's JSON).
fn item_link(site: &str, path_id: &str) -> String {
    let u = url_join(site, path_id);
    match u.strip_suffix(".json") {
        Some(b) => format!("{b}.html"),
        None => u,
    }
}

fn entry(url: String, title: Option<String>) -> Entry {
    let id = uuid_re().captures(&url).map(|c| c[1].to_string());
    Entry { url, id, title, duration: None, uploader: None }
}

/// The section key yt-dlp compares a `/<extra>` path with: `<block name>/<set name>`, spaces as dashes, uppercased.
fn section_key(block: &str, set: &str) -> String {
    [block, set].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("/").replace(' ', "-").to_uppercase()
}

async fn play_playlist(http: &Http, url: &str, base: &str, id: &str, extra: Option<&str>) -> Result<Extracted> {
    let program: Value = http.get_json(&format!("{base}.json"), &[]).await?;
    let extra = extra.map(|e| e.trim_end_matches('/').to_uppercase());
    let mut title = jstr(&program, &["name"]).unwrap_or_else(|| id.to_string());
    let mut entries = Vec::new();
    for b in program["blocks"].as_array().into_iter().flatten() {
        for s in b["sets"].as_array().into_iter().flatten() {
            let set_name = jstr(s, &["name"]).unwrap_or_default();
            if let Some(x) = &extra {
                if *x != section_key(&jstr(b, &["name"]).unwrap_or_default(), &set_name) {
                    continue;
                }
                title = format!("{title} - {set_name}");
            }
            let Some(sid) = jstr(s, &["id"]) else { continue };
            let Ok(medias) = http.get_json(&format!("{base}/{sid}.json"), &[]).await else { continue };
            for m in medias["items"].as_array().into_iter().flatten() {
                let Some(p) = jstr(m, &["path_id"]) else { continue };
                entries.push(entry(item_link("https://www.raiplay.it/", &p), jstr(m, &["name"])));
            }
        }
    }
    Ok(Extracted::Playlist(Playlist { id: id.to_string(), title, extractor: "raiplay:playlist".into(), webpage_url: url.to_string(), uploader: None, entries }))
}

async fn sound_playlist(http: &Http, url: &str, base: &str, id: &str, extra: Option<&str>) -> Result<Extracted> {
    let mut program: Value = http.get_json(&format!("{base}.json"), &[]).await?;
    let mut pid = id.to_string();
    if let Some(x) = extra.map(|e| e.trim_end_matches('/')) {
        pid = format!("{id}_{}", x.replace('/', "_"));
        let path = program["filters"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|f| jstr(f, &["weblink"]).is_some_and(|w| w.contains(x)))
            .and_then(|f| jstr(f, &["path_id"]))
            .ok_or_else(|| ExtractError::unavailable("RaiPlaySound: no such section in this programme"))?;
        program = http.get_json(&url_join("https://www.raiplaysound.it", &path), &[]).await?;
    }
    let cards = program["cards"].as_array().or(program["block"]["cards"].as_array()).cloned().unwrap_or_default();
    let entries = cards
        .iter()
        .filter_map(|c| Some(entry(item_link("https://www.raiplaysound.it/", &jstr(c, &["path_id"])?), jstr(c, &["title"]).or_else(|| jstr(c, &["episode_title"])))))
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: pid.clone(),
        title: jstr(&program, &["title"]).unwrap_or(pid),
        extractor: "raiplaysound:playlist".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

async fn sound(http: &Http, url: &str, json_url: &str) -> Result<Extracted> {
    let media: Value = http.get_json(json_url, &[]).await?;
    let mut relinkers: Vec<String> = Vec::new();
    for v in [&media["downloadable_audio"]["url"], &media["audio"]["url"], &media["live"]["cards"][0]["audio"]["url"]] {
        if let Some(u) = v.as_str().filter(|u| !u.is_empty() && !relinkers.iter().any(|r| r == u)) {
            relinkers.push(u.to_string());
        }
    }
    if relinkers.is_empty() {
        return Err(ExtractError::unavailable("RaiPlaySound: no audio in this item"));
    }
    let mut formats = Vec::new();
    let mut last = None;
    let mut err = None;
    for r in &relinkers {
        match relinker_formats(http, &url_join(url, r)).await {
            Ok((f, info)) => {
                formats.extend(f);
                last = Some(info);
            }
            Err(e) => err = Some(e),
        }
    }
    let Some(info) = last else { return Err(err.unwrap_or_else(|| ExtractError::unavailable("RaiPlaySound: no audio"))) };
    let uid = jstr(&media, &["uniquename"]).map(|u| u.trim_start_matches("ContentItem-").trim_start_matches("Page-").to_string());
    let id = uid.unwrap_or_else(|| uuid_re().captures(json_url).map(|c| c[1].to_string()).unwrap_or_default());
    let ts = match jstr(&media, &["create_date"]) {
        Some(d) => rai_time(&d, &jstr(&media, &["create_time"]).unwrap_or_default()),
        None => jstr(&media, &["live", "create_date"]).and_then(|d| rai_time(&d, "")),
    };
    let podcast = if media["podcast_info"].is_object() { &media["podcast_info"] } else { &media["live"]["cards"][0] };
    let thumbnails: Vec<Thumbnail> = podcast["images"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, v)| v.as_str().filter(|s| !s.is_empty()).map(|s| Thumbnail { url: url_join(url, s), width: None, height: None }))
        .collect();
    let mut title = jstr(&media, &["title"]).or_else(|| jstr(&media, &["episode_title"])).unwrap_or_else(|| id.clone());
    if info.is_live {
        title = format!("{title} {}", chrono_now());
    }
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: if info.is_live { "raiplaysound:live" } else { "raiplaysound" }.into(),
        webpage_url: url.to_string(),
        description: jstr(&media, &["description"]),
        uploader: jstr(&media, &["track_info", "channel"]).map(|s| s.trim().to_string()),
        channel: jstr(podcast, &["title"]),
        duration: info.duration,
        timestamp: if info.is_live { None } else { ts },
        upload_date: if info.is_live { None } else { ts.map(date_from_unix) },
        is_live: Some(info.is_live),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

/// The current UTC time as `YYYY-MM-DD HH:MM`, which yt-dlp appends to a live stream's title.
fn chrono_now() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let d = date_from_unix(now);
    format!("{}-{}-{} {:02}:{:02}", &d[..4], &d[4..6], &d[6..], now % 86400 / 3600, now % 3600 / 60)
}

/// An old `rai.it` / `rai.tv` media page, through its `ContentItem-<id>.html?json` description.
async fn old_item(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (status, media) = http.get_json_status(&format!("https://www.rai.tv/dl/RaiTV/programmi/media/ContentItem-{id}.html?json"), &[]).await?;
    if status == 404 {
        return Err(ExtractError::unavailable("RAI: this media item no longer exists"));
    }
    let kind = jstr(&media, &["type"]).unwrap_or_default();
    let formats = if kind.contains("Audio") {
        let u = jstr(&media, &["audioUrl"]).ok_or_else(|| ExtractError::unavailable("RAI: no audio in this item"))?;
        let ext = jstr(&media, &["formatoAudio"]).filter(|e| !e.is_empty()).unwrap_or_else(|| "mp3".into());
        vec![Format::http(&format!("https-{ext}"), &u, &ext).audio_only(&ext)]
    } else if kind.contains("Video") {
        let u = jstr(&media, &["mediaUri"]).ok_or_else(|| ExtractError::unavailable("RAI: no video in this item"))?;
        relinker_formats(http, &u).await?.0
    } else {
        return Err(ExtractError::unavailable("RAI: not a media item"));
    };
    let thumbnails: Vec<Thumbnail> = ["image", "image_medium", "image_300"]
        .iter()
        .filter_map(|k| jstr(&media, &[k]).filter(|s| !s.is_empty()).map(|s| Thumbnail { url: url_join(url, &s), width: None, height: None }))
        .collect();
    // `03/11/2016`.
    let upload_date = jstr(&media, &["date"]).and_then(|d| {
        let p: Vec<&str> = d.trim().split('/').collect();
        (p.len() == 3 && p[2].len() == 4).then(|| format!("{}{:0>2}{:0>2}", p[2], p[1], p[0]))
    });
    let nonempty = |k: &str| jstr(&media, &[k]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: nonempty("name").or_else(|| nonempty("title")).unwrap_or_else(|| id.to_string()),
        extractor: "rai".into(),
        webpage_url: url.to_string(),
        description: nonempty("desc"),
        uploader: nonempty("author"),
        duration: nonempty("length").and_then(|l| parse_duration(&l)),
        upload_date,
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        subtitles: subtitles_from(url, &media),
        formats,
        ..Default::default()
    }))
}

/// Rai Südtirol: the player's title, date and stream link in the page.
fn sudtirol_page(html: &str) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let grab = |pats: &[&str]| pats.iter().find_map(|p| Regex::new(p).ok()?.captures(html).map(|c| html_unescape(c[1].trim())));
    (
        grab(&[r#"<span class="med_title">(.+?)</span>"#, r"title: '(.+?)',"]),
        grab(&[r#"<span class="med_data">(.+?)</span>"#]),
        grab(&[r#"sources:\s*\[\{file:\s*"(.+?)"\}\]"#, r#"<source\s+src="(.+?)"\s+type="application/x-mpegURL""#]),
        grab(&[r"image: '(.+?)'"]),
    )
}

async fn sudtirol(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let (title, date, media, image) = sudtirol_page(&html);
    let media = media.ok_or_else(|| ExtractError::unavailable("Rai Südtirol: no video on this page"))?;
    let media = url_join(url, &media);
    let formats = match url_ext(&media).as_deref() {
        Some("m3u8") => vec![Format::hls("hls", &media)],
        Some("mp4") => {
            let mut f = Format::http("https-mp4", &media, "mp4");
            (f.width, f.height, f.fps) = (Some(1024), Some(576), Some(25.0));
            (f.vcodec, f.acodec) = (Some("avc1".into()), Some("mp4a".into()));
            vec![f]
        }
        _ => return Err(ExtractError::parse(format!("Rai Südtirol: unknown media file {media}"))),
    };
    // `29.04.2021` style dates.
    let upload_date = date.as_deref().and_then(|d| {
        let p: Vec<&str> = d.split(['.', '/', '-']).map(str::trim).collect();
        (p.len() == 3 && p[2].len() == 4).then(|| format!("{}{:0>2}{:0>2}", p[2], p[1], p[0]))
    });
    let full = [title.clone(), date.clone()].into_iter().flatten().collect::<Vec<_>>().join(" - ");
    let thumb = image.map(|i| url_join("https://raisudtirol.rai.it/", &i));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: if full.is_empty() { id.to_string() } else { full },
        extractor: "raisudtirol".into(),
        webpage_url: url.to_string(),
        uploader: Some("raisudtirol".into()),
        upload_date,
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::PlayPlaylist(base, id, extra) => play_playlist(http, url, &base, &id, extra.as_deref()).await,
        Kind::SoundPlaylist(base, id, extra) => sound_playlist(http, url, &base, &id, extra.as_deref()).await,
        Kind::Sound(json_url) => sound(http, url, &json_url).await,
        Kind::Old(id) => old_item(http, url, &id).await,
        Kind::Sudtirol(id) => sudtirol(http, url, &id).await,
        Kind::Play(json_url) => {
            let media: Value = http.get_json(&json_url, &[]).await?;
            if media["rights_management"]["rights"]["drm"].as_object().is_some_and(|o| !o.is_empty()) {
                return Err(ExtractError::drm("RaiPlay"));
            }
            let video = &media["video"];
            let relinker = jstr(video, &["content_url"]).ok_or_else(|| ExtractError::unavailable("RaiPlay: no video in this item"))?;
            let (formats, r) = relinker_formats(http, &url_join(url, &relinker)).await?;
            let id = jstr(&media, &["id"]).map(|i| i.trim_start_matches("ContentItem-").to_string()).unwrap_or_default();
            let ts = jstr(&media, &["date_published"]).and_then(|d| rai_time(&d, &jstr(&media, &["time_published"]).unwrap_or_default()));
            let thumbnails: Vec<Thumbnail> = media["images"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(_, v)| v.as_str().filter(|s| !s.is_empty()).map(|s| Thumbnail { url: url_join("https://www.raiplay.it/", s), width: None, height: None }))
                .collect();
            Ok(Extracted::Video(Media {
                id,
                title: jstr(&media, &["name"]).unwrap_or_default(),
                extractor: "raiplay".into(),
                webpage_url: url.to_string(),
                description: jstr(&media, &["description"]),
                uploader: jstr(&media, &["program_info", "channel"]).or_else(|| jstr(&media, &["channel"])).map(|s| s.trim().to_string()),
                channel: jstr(&media, &["program_info", "name"]),
                duration: jstr(video, &["duration"]).and_then(|d| parse_duration(&d)).or(r.duration),
                timestamp: if r.is_live { None } else { ts },
                upload_date: if r.is_live { None } else { ts.map(date_from_unix) },
                is_live: Some(r.is_live),
                thumbnail: thumbnails.first().map(|t| t.url.clone()),
                thumbnails,
                subtitles: subtitles_from(url, video),
                formats,
                ..Default::default()
            }))
        }
        Kind::Page => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"<rai\w*-player\s*data='([^']*)'").unwrap());
            let data: Value = re.captures(&html).and_then(|c| serde_json::from_str(&html_unescape(&c[1])).ok()).unwrap_or(Value::Null);
            let Some(relinker) = jstr(&data, &["mediapolis"]).or_else(|| jstr(&data, &["content_url"])) else {
                // Old content: the RaiTV media description has it.
                let path = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
                let id = uuid_re().captures(&path).map(|c| c[1].to_string()).unwrap_or_default();
                return old_item(http, url, &id).await;
            };
            let (formats, r) = relinker_formats(http, &url_join(&page_url, &relinker)).await?;
            let id = uuid_re().captures(url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default().as_str()).map(|c| c[1].to_string()).unwrap_or_default();
            let date = jstr(&data, &["track_info", "date"]);
            let thumb = jstr(&data, &["image"]).map(|i| url_join(&page_url, &i));
            Ok(Extracted::Video(Media {
                id,
                title: jstr(&data, &["title"]).or_else(|| jstr(&data, &["track_info", "title"])).unwrap_or_default(),
                extractor: "rai".into(),
                webpage_url: page_url.clone(),
                description: jstr(&data, &["summary"]),
                uploader: jstr(&data, &["track_info", "editor"]),
                duration: r.duration,
                upload_date: date.as_deref().and_then(crate::extract::util::date_from_iso),
                is_live: Some(r.is_live),
                thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
                thumbnail: thumb,
                subtitles: subtitles_from(&page_url, &data),
                formats,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_relinker_and_qualities() {
        let u = "https://www.raiplay.it/video/2026/12/Albania-il-boom---Porta-a-porta-17122026-d7f6e279-6eec-4d64-ae2e-c69358b6044e.html";
        assert!(matches!(kind(u), Some(Kind::Play(j)) if j.ends_with("-d7f6e279-6eec-4d64-ae2e-c69358b6044e.json")));
        assert!(matches!(kind("https://www.raiplay.it/dirette/rainews24"), Some(Kind::Play(j)) if j == "https://www.raiplay.it/dirette/rainews24.json"));
        assert!(matches!(kind("https://www.rainews.it/video/2026/02/x-8aac156a-b08d-4e2b-8de3-961a593923d8.html"), Some(Kind::Page)));
        assert!(matches!(kind("https://www.raiplay.it/programmi/portaaporta"), Some(Kind::PlayPlaylist(..))));
        assert!(kind("https://www.raiplay.it/").is_none());
        let xml = "<Mediapolis>\n\t<url type=\"content\">\n\t\t<![CDATA[https://vod.rai/x/31115511_,1800,2400/playlist.m3u8?h=1]]>\n\t</url>\n\t<url type=\"bumper\"></url>\n\t<is_live>N</is_live>\n\t<geoprotection>N</geoprotection>\n\t<duration>00:02:45</duration>\n\t<license_url>\n\t\t<![CDATA[{}]]>\n\t</license_url></Mediapolis>";
        let r = parse_relinker(xml);
        assert_eq!(r.url.as_deref(), Some("https://vod.rai/x/31115511_,1800,2400/playlist.m3u8?h=1"));
        assert_eq!((r.is_live, r.duration, r.drm, r.geo), (false, Some(165.0), false, false));
        assert_eq!(playlist_qualities(r.url.as_deref().unwrap()), vec![1800, 2400]);
        assert_eq!(rai_time("18-12-2026", "09:59"), crate::extract::util::unix_from_iso("2026-12-18T08:59:00Z"));
    }

    #[test]
    fn other_kinds() {
        assert_eq!(
            kind("https://www.raiplay.it/programmi/nondirloalmiocapo/"),
            Some(Kind::PlayPlaylist("https://www.raiplay.it/programmi/nondirloalmiocapo".into(), "nondirloalmiocapo".into(), None))
        );
        assert_eq!(
            kind("https://www.raiplay.it/programmi/nondirloalmiocapo/episodi/stagione-2/"),
            Some(Kind::PlayPlaylist("https://www.raiplay.it/programmi/nondirloalmiocapo".into(), "nondirloalmiocapo".into(), Some("episodi/stagione-2".into())))
        );
        assert_eq!(section_key("Episodi", "Stagione 2"), "EPISODI/STAGIONE-2");
        assert_eq!(
            kind("https://www.raiplaysound.it/audio/2021/12/IL-RUGGITO-DEL-CONIGLIO-1ebae2a7-7cdb-42bb-842e-fe0d193e9707.html"),
            Some(Kind::Sound("https://www.raiplaysound.it/audio/2021/12/IL-RUGGITO-DEL-CONIGLIO-1ebae2a7-7cdb-42bb-842e-fe0d193e9707.json".into()))
        );
        assert_eq!(kind("https://www.raiplaysound.it/radio2"), Some(Kind::Sound("https://www.raiplaysound.it/radio2.json".into())));
        assert!(matches!(kind("https://www.raiplaysound.it/programmi/ilruggitodelconiglio/puntate/prima-stagione-1995"), Some(Kind::SoundPlaylist(_, i, Some(x))) if i == "ilruggitodelconiglio" && x == "puntate/prima-stagione-1995"));
        assert!(matches!(kind("https://www.raiplaysound.it/playlist/x"), Some(Kind::SoundPlaylist(..))));
        assert_eq!(kind("https://www.rai.it/dl/RaiTV/programmi/media/ContentItem-efb17665-691c-45d5-a60c-5301333cbb0c.html"), Some(Kind::Old("efb17665-691c-45d5-a60c-5301333cbb0c".into())));
        assert_eq!(kind("https://www.raisport.rai.it/dl/raiSport/media/rassegna-stampa-04a9f4bd-b563-40cf-82a6-aad3529cb4a9.html"), Some(Kind::Old("04a9f4bd-b563-40cf-82a6-aad3529cb4a9".into())));
        assert_eq!(kind("https://raisudtirol.rai.it/la/index.php?media=Ptv1619729460"), Some(Kind::Sudtirol("Ptv1619729460".into())));
        assert_eq!(kind("https://raisudtirol.rai.it/it/kidsplayer.php?lang=it&media=GUGGUG_P1.smil"), Some(Kind::Sudtirol("GUGGUG_P1".into())));
        assert_eq!(kind("https://raibz.rai.it/de/index.php?media=Ptv1751660400"), Some(Kind::Sudtirol("Ptv1751660400".into())));
        assert_eq!(item_link("https://www.raiplay.it/", "/video/2018/09/x-4e2375e9-502a-4fc4-8af9-851078255ca0.json"), "https://www.raiplay.it/video/2018/09/x-4e2375e9-502a-4fc4-8af9-851078255ca0.html");
        let html = "<span class=\"med_title\">GUGGUG! La Prospettiva</span><span class=\"med_data\">29.04.2021</span> sources: [{file: \"https://x/v.mp4\"}] image: '/img/a.jpg'";
        let (t, d, m, i) = sudtirol_page(html);
        assert_eq!((t.as_deref(), d.as_deref(), m.as_deref(), i.as_deref()), (Some("GUGGUG! La Prospettiva"), Some("29.04.2021"), Some("https://x/v.mp4"), Some("/img/a.jpg")));
    }
}
