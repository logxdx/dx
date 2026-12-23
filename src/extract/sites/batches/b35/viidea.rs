//! Viidea lecture portals (VideoLectures.NET and the other Viidea hosts: `<host>/[lecture/]<slug>[/video/<part>]`).
//! VideoLectures.NET now runs on a JSON backend (`backend.videolectures.net/api/v2`): a slug names a video (its
//! parts as MP4s with subtitles) or an event (its videos as a playlist). The other hosts keep the old player: the
//! page's `cfg` names the lecture and its parts, each part a SMIL file; an event lists its lectures in a drill-down.

use super::common::{js_object_after, re};
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const BACKEND: &str = "https://backend.videolectures.net/api/v2";

/// (host, slug, explicit part).
fn parse(url: &str) -> Option<(String, String, Option<String>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^https?://(?:www\.)?(videolectures\.net|flexilearn\.viidea\.net|presentations\.ocwconsortium\.org|video\.travel-zoom\.si|video\.pomp-forum\.si|tv\.nil\.si|video\.hekovnik\.com|video\.szko\.si|kpk\.viidea\.com|inside\.viidea\.net|video\.kiberpipa\.org|bvvideo\.si|kongres\.viidea\.net|edemokracija\.viidea\.com)(?:/lecture)?/([^/?#]+)(?:/video/(\d+))?/*(?:[#?].*)?$",
    )
    .captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c.get(3).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some_and(|(_, slug, _)| !matches!(slug.as_str(), "search" | "about" | "login" | "register" | "categories" | "events" | "authors"))
}

/// One part of a VideoLectures.NET video as a video.
fn vl_part(v: &Value, p: &Value, multi: bool, url: &str) -> Option<Media> {
    let video = jstr(p, &["video_url"])?;
    let n = jstr(p, &["part_number"]).unwrap_or_else(|| "1".into());
    let slug = jstr(v, &["slug"]).unwrap_or_default();
    let id = jstr(v, &["id"]).unwrap_or_else(|| slug.clone());
    let title = jstr(v, &["title"]).unwrap_or_else(|| slug.clone());
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in p["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let lang = jstr(s, &["language"]).unwrap_or_else(|| "und".into());
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: None });
    }
    let ts = jstr(v, &["date"]).and_then(|d| unix_from_iso(&d));
    let ext = crate::extract::util::url_ext(&video).unwrap_or_else(|| "mp4".into());
    Some(Media {
        id: if multi { format!("{id}_part{n}") } else { id },
        title: if multi { format!("{title} (Part {n})") } else { title },
        extractor: "Viidea".into(),
        webpage_url: url.into(),
        description: jstr(v, &["description"]),
        duration: jnum(p, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(v, &["total_views"]).map(|n| n as u64),
        uploader: v["authors"][0]["name"].as_str().map(str::to_string),
        thumbnail: jstr(p, &["thumbnail"]),
        subtitles,
        formats: vec![Format::http(&ext, &video, &ext)],
        ..Default::default()
    })
}

async fn videolectures(http: &Http, url: &str, slug: &str, part: Option<String>) -> Result<Extracted> {
    let kind = http.get_json(&format!("{BACKEND}/slug/{slug}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("VideoLectures.NET: no such lecture"),
        _ => e,
    })?;
    match jstr(&kind, &["entity_type"]).as_deref() {
        Some("event") => {
            let ev = http.get_json(&format!("{BACKEND}/events/slug/{slug}"), &[]).await?;
            let mut entries = Vec::new();
            let mut add = |v: &Value| {
                if let Some(s) = jstr(v, &["slug"]) {
                    entries.push(Entry { url: format!("https://videolectures.net/{s}/"), id: jstr(v, &["id"]), title: jstr(v, &["title"]), ..Default::default() });
                }
            };
            for s in ev["sections"].as_array().into_iter().flatten() {
                for v in s["videos"].as_array().into_iter().flatten() {
                    add(v);
                }
            }
            for v in ev["unsectioned_videos"].as_array().into_iter().flatten().chain(ev["children"].as_array().into_iter().flatten()) {
                add(v);
            }
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&ev, &["id"]).unwrap_or_else(|| slug.into()),
                title: jstr(&ev, &["title"]).unwrap_or_else(|| slug.into()),
                extractor: "Viidea".into(),
                webpage_url: url.into(),
                uploader: None,
                entries,
            }))
        }
        _ => {
            let v = http.get_json(&format!("{BACKEND}/videos/slug/{slug}"), &[]).await?;
            let parts: Vec<&Value> = v["parts"].as_array().into_iter().flatten().filter(|p| p["visible"].as_bool() != Some(false)).collect();
            let multi = parts.len() > 1;
            if let Some(n) = part.or_else(|| (!multi).then(|| "1".into())) {
                let p = parts
                    .iter()
                    .find(|p| jstr(p, &["part_number"]).as_deref() == Some(n.as_str()))
                    .or(parts.first().filter(|_| !multi))
                    .ok_or_else(|| ExtractError::unavailable("VideoLectures.NET: no such part"))?;
                return vl_part(&v, p, multi, url).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("VideoLectures.NET: this part has no video"));
            }
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&v, &["id"]).unwrap_or_else(|| slug.into()),
                title: jstr(&v, &["title"]).unwrap_or_else(|| slug.into()),
                extractor: "Viidea".into(),
                webpage_url: url.into(),
                uploader: None,
                entries: parts
                    .iter()
                    .filter_map(|p| {
                        let n = jstr(p, &["part_number"])?;
                        Some(Entry { url: format!("https://videolectures.net/{slug}/video/{n}/"), id: Some(n), ..Default::default() })
                    })
                    .collect(),
            }))
        }
    }
}

/// The media of a Viidea SMIL file: (formats, duration).
fn smil_formats(xml: &str, smil_url: &str) -> (Vec<Format>, Option<f64>) {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return (Vec::new(), None) };
    let base = doc
        .descendants()
        .find(|n| n.tag_name().name() == "meta" && (n.attribute("base").is_some() || n.attribute("name") == Some("httpBase")))
        .and_then(|n| n.attribute("base").or(n.attribute("content")))
        .unwrap_or(smil_url)
        .to_string();
    let dur = doc.descendants().find(|n| n.tag_name().name() == "switch").and_then(|n| n.attribute("dur")).and_then(|d| crate::extract::util::parse_duration(d.trim_end_matches('s')));
    let mut out = Vec::new();
    for (i, n) in doc.descendants().filter(|n| matches!(n.tag_name().name(), "video" | "audio")).enumerate() {
        let Some(src) = n.attribute("src") else { continue };
        let u = url_join(&base, src);
        if !u.starts_with("http") {
            continue;
        }
        if u.contains(".m3u8") {
            out.push(Format::hls("hls", &u));
            continue;
        }
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&format!("http-{i}"), &u, &ext);
        f.width = n.attribute("width").and_then(|w| w.parse().ok());
        f.height = n.attribute("height").and_then(|h| h.parse().ok());
        f.tbr = n.attribute("system-bitrate").and_then(|b| b.parse::<f64>().ok()).map(|b| b / 1000.0);
        out.push(f);
    }
    (out, dur)
}

async fn viidea(http: &Http, url: &str, slug: &str, explicit: Option<String>) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let cfg = js_object_after(&page, r"cfg\s*:").ok_or_else(|| ExtractError::parse("Viidea: no player setup on this page"))?;
    let lecture_id = jstr(&cfg, &["obj_id"]).ok_or_else(|| ExtractError::parse("Viidea: no lecture id"))?;
    let livepipe = jstr(&cfg, &["livepipe"]).unwrap_or_default();
    let base = if livepipe.starts_with("//") { format!("http:{livepipe}") } else { livepipe };
    let (status, d) = super::common::get_json_status(http, &format!("{base}/site/api/lecture/{lecture_id}?format=json"), &[]).await?;
    if status >= 400 {
        return Err(ExtractError::unavailable(format!("Viidea: {}", jstr(&d, &["detail"]).unwrap_or_else(|| format!("answered {status}")))));
    }
    let lec = &d["lecture"][0];
    let title = jstr(lec, &["title"]).unwrap_or_else(|| slug.into());
    let ts = jstr(lec, &["time"]).and_then(|t| unix_from_iso(&t));
    let parts: Vec<String> = cfg["videos"].as_array().into_iter().flatten().filter_map(|v| jstr(v, &[])).collect();
    let multi = parts.len() > 1;
    let event = jstr(lec, &["type"]).as_deref() == Some("evt");
    if let Some(p) = explicit.clone().or_else(|| (!multi && !event).then(|| parts.first().cloned()).flatten()) {
        let smil_url = format!("{base}/{slug}/video/{p}/smil.xml");
        let (_, xml) = http.get_text(&smil_url, &[]).await?;
        let (formats, duration) = smil_formats(&xml, &smil_url);
        return Ok(Extracted::Video(Media {
            id: if multi { format!("{lecture_id}_part{p}") } else { lecture_id },
            title: if multi { format!("{title} (Part {p})") } else { title },
            extractor: "Viidea".into(),
            webpage_url: url.into(),
            description: jstr(lec, &["description_wiki"]),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            duration,
            formats,
            ..Default::default()
        }));
    }
    let site = crate::extract::util::origin(url).unwrap_or_default();
    let mut entries: Vec<Entry> =
        parts.iter().map(|p| Entry { url: format!("{site}/{slug}/video/{p}/"), id: Some(format!("{lecture_id}_part{p}")), ..Default::default() }).collect();
    if parts.is_empty() || event {
        let (_, html) = http.get_text(&format!("{base}/site/ajax/drilldown/?id={lecture_id}"), &[]).await?;
        static A: OnceLock<regex::Regex> = OnceLock::new();
        for c in re(&A, r#"<a[^>]+href=["']([^"']+)["'][^>]+id=["']lec=\d+"#).captures_iter(&html) {
            entries.push(Entry { url: url_join(url, &html_unescape(&c[1])), ..Default::default() });
        }
    }
    Ok(Extracted::Playlist(Playlist { id: lecture_id, title, extractor: "Viidea".into(), webpage_url: url.into(), uploader: None, entries }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (host, slug, part) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if host == "videolectures.net" {
        return videolectures(http, url, &slug, part).await;
    }
    viidea(http, url, &slug, part).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(parse("http://videolectures.net/promogram_igor_mekjavic_eng/"), Some(("videolectures.net".into(), "promogram_igor_mekjavic_eng".into(), None)));
        assert_eq!(parse("http://videolectures.net/mlss09uk_bishop_ibi/video/2/").unwrap().2.as_deref(), Some("2"));
        assert!(matches("http://tv.nil.si/lecture/x_y"));
        assert!(!matches("https://videolectures.net/search?q=x"));
        assert!(!matches("https://videolectures.net/a/b/c"));
    }

    #[test]
    fn parts() {
        let v = json!({"id": 29461, "slug": "s", "title": "T", "date": "2013-10-14", "parts": [
            {"part_number": 1, "duration": 565.35, "video_url": "https://m/a.mp4?x=1", "subtitles": [{"language": "en", "url": "https://m/s.vtt"}]}]});
        let m = vl_part(&v, &v["parts"][0], false, "https://videolectures.net/s/").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str(), m.formats[0].ext.as_str()), ("29461", "T", "mp4"));
        assert_eq!(m.subtitles["en"][0].url, "https://m/s.vtt");
        let (f, d) = smil_formats(r#"<smil><head><meta base="https://h/v/"/></head><body><switch dur="565s"><video src="a.mp4" width="640" height="360" system-bitrate="800000"/></switch></body></smil>"#, "https://x/");
        assert_eq!((f[0].url.as_str(), f[0].height, d), ("https://h/v/a.mp4", Some(360), Some(565.0)));
    }
}
