//! ORF: ORF ON (`on.orf.at/video/<id>[/<segment>]`, the TV library) through the TVthek API, the radio stations'
//! 7-day player (`<station>.orf.at/player/<date>/<show>`, `radiothek.orf.at/<station>/<date>/<show>`) and ORF Sound
//! podcasts (`sound.orf.at/podcast/...`) through ORF's audio API, and the legacy FM4 / iptv.ORF.at story videos.
//! Programmes cleared only for Austria answer GEO_BLOCKED from elsewhere; radio and podcasts aren't limited.

use super::common::{item_link, search, split_item};
use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, meta, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Protocol, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

/// station slug -> (audio API station, loopstream channel).
const STATIONS: &[(&str, &str, &str)] = &[
    ("fm4", "fm4", "fm4"),
    ("noe", "noe", "oe2n"),
    ("wien", "wie", "oe2w"),
    ("burgenland", "bgl", "oe2b"),
    ("ooe", "ooe", "oe2o"),
    ("steiermark", "stm", "oe2st"),
    ("kaernten", "ktn", "oe2k"),
    ("salzburg", "sbg", "oe2s"),
    ("tirol", "tir", "oe2t"),
    ("vorarlberg", "vbg", "oe2v"),
    ("oe3", "oe3", "oe3"),
    ("oe1", "oe1", "oe1"),
];

const PODCAST_STATIONS: &[&str] = &["bgl", "fm4", "ktn", "noe", "oe1", "oe3", "ooe", "sbg", "stm", "tir", "tv", "vbg", "wie"];

#[derive(Debug, PartialEq)]
enum Kind {
    On { id: String, segment: Option<String> },
    Radio { station: &'static str, date: String, show: String },
    Podcast { station: String, show: String, id: String },
    Story { fm4: bool, id: String },
}

fn station(slug: &str) -> Option<&'static str> {
    STATIONS.iter().find(|s| s.0 == slug).map(|s| s.0)
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let ps: Vec<&str> = p.iter().map(String::as_str).collect();
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    let slug = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    match (h.as_str(), ps.as_slice()) {
        ("on.orf.at", ["video", id, rest @ ..]) if digits(id) => {
            let segment = rest.first().filter(|s| digits(s)).map(|s| s.to_string());
            Some(Kind::On { id: id.to_string(), segment })
        }
        ("radiothek.orf.at", [st, date, show, ..]) if digits(date) && word(show) => {
            Some(Kind::Radio { station: station(st)?, date: date.to_string(), show: show.to_string() })
        }
        ("sound.orf.at", ["podcast", st, show, id, ..]) if PODCAST_STATIONS.contains(st) && slug(show) && slug(id) => {
            Some(Kind::Podcast { station: st.to_string(), show: show.to_string(), id: id.to_string() })
        }
        ("fm4.orf.at", ["stories", id, ..]) if digits(id) => Some(Kind::Story { fm4: true, id: id.to_string() }),
        ("iptv.orf.at", ["stories", id, ..]) if digits(id) => Some(Kind::Story { fm4: false, id: id.to_string() }),
        (h, ["player", date, show, ..]) if digits(date) && word(show) => {
            let st = h.strip_suffix(".orf.at")?;
            Some(Kind::Radio { station: station(st)?, date: date.to_string(), show: show.to_string() })
        }
        ("iptv.orf.at", []) => {
            // `iptv.orf.at/#/stories/<id>`.
            let frag = url.split_once('#')?.1;
            let id = frag.trim_start_matches('/').strip_prefix("stories/")?.trim_end_matches('/');
            digits(id).then(|| Kind::Story { fm4: false, id: id.to_string() })
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The TVthek API's id for an episode: base64 of a fixed prefix and the id, as the ORF ON web player sends it.
fn encrypted_id(id: &str) -> String {
    let raw = format!("3dSlfek03nsLKdj4Jsd{id}");
    let mut s = super::common::b64url(raw.as_bytes()).replace('-', "+").replace('_', "/");
    while s.len() % 4 != 0 {
        s.push('=');
    }
    s
}

/// Formats and subtitles of an ORF ON episode or segment. The adaptive HLS playlist holds every rendition; the
/// single-quality ones are kept only when there is no adaptive one.
fn on_formats(v: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>, bool) {
    let mut formats = Vec::new();
    let mut drm = false;
    let hls: Vec<&Value> = v["sources"]["hls"].as_array().into_iter().flatten().collect();
    let has_adaptive = hls.iter().any(|s| s["is_adaptive_stream"].as_bool() == Some(true) && s["is_drm_protected"].as_bool() != Some(true));
    for s in hls {
        let Some(u) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if s["is_drm_protected"].as_bool() == Some(true) {
            drm = true;
            continue;
        }
        if has_adaptive && s["is_adaptive_stream"].as_bool() != Some(true) {
            continue;
        }
        let q = jstr(s, &["quality_key"]).unwrap_or_default();
        let mut f = Format::hls(&format!("hls-{q}"), &u);
        f.format_note = jstr(s, &["quality_description"]);
        formats.push(f);
    }
    for s in v["sources"]["dash"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if s["is_drm_protected"].as_bool() == Some(true) {
            drm = true;
            continue;
        }
        if formats.iter().any(|f: &Format| f.protocol == Protocol::Dash) {
            continue;
        }
        let mut f = Format::dash(&format!("dash-{}", jstr(s, &["quality_key"]).unwrap_or_default()), &u);
        f.preference = Some(-1);
        formats.push(f);
    }
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for (key, ext) in [("vtt_url", "vtt"), ("ttml_url", "ttml"), ("srt_url", "srt"), ("sami_url", "smi"), ("xml_url", "xml"), ("stl_url", "stl")] {
        if let Some(u) = jstr(&v["_embedded"]["subtitle"], &[key]).filter(|u| u.starts_with("http")) {
            subs.entry("de".into()).or_default().push(Subtitle { url: u, ext: ext.into(), name: None });
        }
    }
    (formats, subs, drm)
}

fn on_media(v: &Value, id: &str, url: &str) -> Media {
    let (formats, subtitles, _) = on_formats(v);
    let ts = jstr(v, &["date"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(v, &["_embedded", "image", "public_urls", "highlight_teaser", "url"])
        .or_else(|| jstr(v, &["_embedded", "image", "public_urls", "reference", "url"]));
    Media {
        id: id.to_string(),
        title: jstr(v, &["title"]).or_else(|| jstr(v, &["headline"])).unwrap_or_else(|| id.to_string()),
        extractor: "orf:on".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["description"]).or_else(|| jstr(v, &["share_subject"])),
        duration: jnum(v, &["duration_seconds"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(v, &["_embedded", "channel", "name"]),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        age_limit: jstr(v, &["age_classification"]).and_then(|a| a.trim_end_matches('+').parse().ok()),
        subtitles,
        formats,
        ..Default::default()
    }
}

async fn extract_on(http: &Http, url: &str, id: &str, segment: Option<&str>) -> Result<Extracted> {
    let v = http
        .get_json(&format!("https://api-tvthek.orf.at/api/v4.3/public/episode/encrypted/{}", encrypted_id(id)), &[])
        .await?;
    let segments: Vec<&Value> = v["_embedded"]["segments"].as_array().into_iter().flatten().filter(|s| s["id"].is_number() || s["id"].is_string()).collect();
    let seg_id = |s: &Value| s["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(s, &["id"])).unwrap_or_default();
    let base = url.split(['?', '#']).next().unwrap_or(url).to_string();
    let media = if let Some(seg) = segment.and_then(|sid| segments.iter().find(|s| seg_id(s) == sid)) {
        on_media(seg, &seg_id(seg), &base)
    } else {
        let whole = on_media(&v, id, &base);
        if whole.formats.is_empty() && !segments.is_empty() && !on_formats(&v).2 {
            // Only the segments can be played: a playlist of them.
            let entries = segments
                .iter()
                .map(|s| Entry {
                    url: format!("https://on.orf.at/video/{id}/{}", seg_id(s)),
                    id: Some(seg_id(s)),
                    title: jstr(s, &["title"]).or_else(|| jstr(s, &["headline"])),
                    duration: jnum(s, &["duration_seconds"]),
                    ..Default::default()
                })
                .collect();
            return Ok(Extracted::Playlist(Playlist {
                id: id.to_string(),
                title: whole.title,
                extractor: "orf:on".into(),
                webpage_url: base,
                entries,
                ..Default::default()
            }));
        }
        whole
    };
    if media.formats.is_empty() {
        if v["is_drm_protected"].as_bool() == Some(true) || on_formats(&v).2 {
            return Err(ExtractError::drm("ORF ON"));
        }
        return Err(ExtractError::unavailable("ORF ON: no streams for this video (expired or not yet online)"));
    }
    // `right: austria`: outside Austria the CDN redirects the playlists to an "insert_geoprotection" notice clip.
    if jstr(&v, &["right"]).as_deref() == Some("austria") || media.formats[0].url.contains("/cms-austria/") {
        let geo = match http.get_text(&media.formats[0].url, &[]).await {
            Ok((final_url, _)) => final_url.contains("geoprotection"),
            Err(e) => matches!(e.code, "HTTP_FORBIDDEN" | "GEO_BLOCKED"),
        };
        if geo {
            return Err(ExtractError::new("GEO_BLOCKED", "ORF ON: this video plays only in Austria (try --proxy)"));
        }
    }
    Ok(Extracted::Video(media))
}

async fn extract_radio(http: &Http, url: &str, slug: &str, date: &str, show: &str) -> Result<Extracted> {
    let (_, api_station, loop_station) = STATIONS.iter().find(|s| s.0 == slug).copied().ok_or_else(|| ExtractError::unsupported(url))?;
    let data = http.get_json(&format!("https://audioapi.orf.at/{api_station}/api/json/current/broadcast/{show}/{date}"), &[]).await?;
    let title = jstr(&data, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| show.to_string());
    let streams: Vec<&Value> = data["streams"].as_array().into_iter().flatten().filter(|s| jstr(s, &["loopStreamId"]).is_some()).collect();
    if streams.is_empty() {
        return Err(ExtractError::unavailable("ORF Radio: this broadcast is no longer online (shows stay 7 days)"));
    }
    let description = jstr(&data, &["subtitle"]).map(|s| html_unescape(&Regex::new(r"<[^>]+>").unwrap().replace_all(&s.replace("<br/>", "\n"), "")));
    let media: Vec<Media> = streams
        .iter()
        .map(|s| {
            let item = jstr(s, &["loopStreamId"]).unwrap_or_default();
            let id = item.trim_end_matches(".mp3").to_string();
            let start = jnum(s, &["start"]).map(|ms| (ms / 1000.0) as i64);
            let end = jnum(s, &["end"]).map(|ms| (ms / 1000.0) as i64);
            let u = format!("https://loopstream01.apa.at/?channel={loop_station}&id={item}");
            Media {
                id,
                title: title.clone(),
                extractor: "orf:radio".into(),
                webpage_url: url.to_string(),
                description: description.clone(),
                timestamp: start,
                upload_date: start.map(date_from_unix),
                duration: start.zip(end).map(|(a, b)| (b - a) as f64).filter(|d| *d > 0.0),
                formats: vec![Format::http("mp3", &u, "mp3").audio_only("mp3")],
                ..Default::default()
            }
        })
        .collect();
    let (page, item) = split_item(url);
    if let Some(item) = item {
        return media.into_iter().find(|m| m.id == item).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("ORF Radio: no such part of this broadcast"));
    }
    if media.len() == 1 {
        return Ok(Extracted::Video(media.into_iter().next().unwrap()));
    }
    // A broadcast split in several files: entries that each pick one.
    let entries = media
        .iter()
        .map(|m| Entry { url: item_link(&page, &m.id), id: Some(m.id.clone()), title: Some(m.title.clone()), duration: m.duration, ..Default::default() })
        .collect();
    Ok(Extracted::Playlist(Playlist { id: show.to_string(), title, extractor: "orf:radio".into(), webpage_url: page, entries, ..Default::default() }))
}

async fn extract_podcast(http: &Http, url: &str, station: &str, show: &str, id: &str) -> Result<Extracted> {
    let data = http.get_json(&format!("https://audioapi.orf.at/radiothek/api/2.0/podcast/{station}/{show}/{id}"), &[]).await?;
    let p = &data["payload"];
    let u = jstr(p, &["enclosures", "0", "url"]).ok_or_else(|| ExtractError::unavailable("ORF Sound: this episode is no longer online"))?;
    let ext = url_ext(&u).unwrap_or_else(|| "mp3".into());
    let ts = jstr(p, &["published"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(p, &["image", "image", "versions", "0", "path"]).or_else(|| jstr(p, &["podcast", "image", "image", "versions", "0", "path"]));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(p, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "orf:podcast".into(),
        webpage_url: url.to_string(),
        description: jstr(p, &["description"]).map(|d| html_unescape(&Regex::new(r"<[^>]+>").unwrap().replace_all(&d.replace("<br/>", "\n"), ""))),
        channel: jstr(p, &["podcast", "title"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(p, &["duration"]).map(|ms| ms / 1000.0),
        thumbnail: thumb,
        formats: vec![Format::http("mp3", &u, &ext).audio_only(if ext == "mp3" { "mp3" } else { "aac" })],
        ..Default::default()
    }))
}

/// The legacy story videos: `bits.orf.at` file data and a load balancer that names the HLS playlist.
async fn extract_story(http: &Http, url: &str, fm4: bool, story: &str) -> Result<Extracted> {
    let page_url = if fm4 { url.to_string() } else { format!("https://iptv.orf.at/stories/{story}") };
    let (final_url, html) = http.get_text(&page_url, &[]).await?;
    let mut ids: Vec<String> = Vec::new();
    for c in Regex::new(r#"data-video(?:id)?="(\d+)""#).unwrap().captures_iter(&html) {
        if !ids.contains(&c[1].to_string()) {
            ids.push(c[1].to_string());
        }
    }
    let suffix = if fm4 { " - fm4.ORF.at" } else { " - iptv.ORF.at" };
    let page_title = meta(&html, &["og:title"]).map(|t| t.trim_end_matches(suffix).to_string());
    if ids.is_empty() {
        // Newer stories embed ORF ON videos or YouTube.
        if let Some(u) = search(&html, &[r#"(https://on\.orf\.at/video/\d+[^"'\s<]*)"#, r#"(https://www\.youtube(?:-nocookie)?\.com/embed/[\w-]{11})"#]) {
            return Ok(Extracted::Url { url: u });
        }
        if !final_url.contains("/stories/") {
            return Err(ExtractError::unavailable("ORF: this story is no longer online"));
        }
        return Err(ExtractError::unavailable("ORF: no video in this story"));
    }
    let mut out = Vec::new();
    for (idx, vid) in ids.iter().enumerate() {
        let data = http.get_json(&format!("https://bits.orf.at/filehandler/static-api/json/current/data.json?file={vid}"), &[]).await?;
        let d = &data[0];
        let src = if fm4 { &d["sources"]["q8c"] } else { &d["sources"]["default"] };
        let Some(lb) = jstr(src, &["loadBalancerUrl"]) else { continue };
        let (_, body) = http.get_text(&lb, &[]).await?;
        let rendition = crate::extract::util::json_after(&body, "(").or_else(|| serde_json::from_str(body.trim()).ok()).unwrap_or(Value::Null);
        let mut formats = Vec::new();
        for (fid, fu) in rendition["redirect"].as_object().into_iter().flatten() {
            let Some(fu) = fu.as_str() else { continue };
            if url_ext(fu).as_deref() == Some("m3u8") {
                let mut f = Format::hls(fid, fu);
                f.width = jnum(src, &["videoWidth"]).map(|n| n as u32);
                f.height = jnum(src, &["videoHeight"]).map(|n| n as u32);
                formats.push(f);
            }
        }
        if formats.is_empty() {
            continue;
        }
        let mut title = page_title.clone().unwrap_or_else(|| vid.clone());
        if idx >= 1 {
            title = format!("{title} ({})", idx + 1);
        }
        out.push(Media {
            id: vid.clone(),
            title,
            extractor: if fm4 { "orf:fm4:story" } else { "orf:iptv" }.into(),
            webpage_url: final_url.clone(),
            description: meta(&html, &["og:description"]),
            duration: jnum(d, &["duration"]).map(|ms| ms / 1000.0),
            thumbnail: jstr(src, &["preview"]),
            formats,
            ..Default::default()
        });
    }
    match out.len() {
        0 => Err(ExtractError::unavailable("ORF: the videos of this story are no longer online")),
        1 => Ok(Extracted::Video(out.remove(0))),
        _ => Err(ExtractError::unavailable("ORF: several videos in this story; the legacy player API no longer serves them one by one")),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::On { id, segment } => extract_on(http, url, &id, segment.as_deref()).await,
        Kind::Radio { station, date, show } => extract_radio(http, url, station, &date, &show).await,
        Kind::Podcast { station, show, id } => extract_podcast(http, url, &station, &show, &id).await,
        Kind::Story { fm4, id } => extract_story(http, url, fm4, &id).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_api_ids() {
        assert_eq!(kind("https://on.orf.at/video/14210000/school-of-champions-48"), Some(Kind::On { id: "14210000".into(), segment: None }));
        assert_eq!(
            kind("https://on.orf.at/video/14226549/15639808/jugendbande-einbrueche-aus-langeweile"),
            Some(Kind::On { id: "14226549".into(), segment: Some("15639808".into()) })
        );
        assert_eq!(kind("https://radiothek.orf.at/ooe/20220801/OGMO"), Some(Kind::Radio { station: "ooe", date: "20220801".into(), show: "OGMO".into() }));
        assert_eq!(kind("https://ooe.orf.at/player/20220801/OGMO"), Some(Kind::Radio { station: "ooe", date: "20220801".into(), show: "OGMO".into() }));
        assert_eq!(kind("http://oe1.orf.at/player/20170108/456544").map(|k| matches!(k, Kind::Radio { .. })), Some(true));
        assert_eq!(
            kind("https://sound.orf.at/podcast/oe3/fruehstueck-bei-mir/nicolas-stockhammer-15102023"),
            Some(Kind::Podcast { station: "oe3".into(), show: "fruehstueck-bei-mir".into(), id: "nicolas-stockhammer-15102023".into() })
        );
        assert_eq!(kind("http://fm4.orf.at/stories/2865738/"), Some(Kind::Story { fm4: true, id: "2865738".into() }));
        assert_eq!(kind("http://iptv.orf.at/stories/2275236/"), Some(Kind::Story { fm4: false, id: "2275236".into() }));
        assert_eq!(kind("http://iptv.orf.at/#/stories/2275236"), Some(Kind::Story { fm4: false, id: "2275236".into() }));
        assert!(kind("https://orf.at/stories/3400000/").is_none());
        assert!(kind("https://foo.orf.at/player/20220801/OGMO").is_none());
        assert_eq!(encrypted_id("14210000"), "M2RTbGZlazAzbnNMS2RqNEpzZDE0MjEwMDAw");
        let v = serde_json::json!({"sources": {"hls": [
            {"quality_key": "Q4A", "src": "https://x/Q4A.mp4/playlist.m3u8", "is_adaptive_stream": false},
            {"quality_key": "QXA", "src": "https://x/QXA.mp4/playlist.m3u8", "is_adaptive_stream": true}],
            "dash": [{"quality_key": "QXA", "src": "https://x/manifest.mpd", "is_drm_protected": true}]},
            "_embedded": {"subtitle": {"srt_url": "https://x/s.srt", "ttml_url": null}}});
        let (f, s, drm) = on_formats(&v);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls-QXA"]);
        assert!(drm);
        assert_eq!(s["de"][0].ext, "srt");
    }
}
