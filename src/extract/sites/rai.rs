//! RAI: RaiPlay videos (`raiplay.it/video/.../<slug>-<uuid>.html`) and live channels (`raiplay.it/dirette/<ch>`), and
//! the players on `rainews.it` and `raicultura.it` video pages. Every one goes through RAI's "relinker", which hands
//! out the HLS playlist (signed for a few minutes) and, when the programme allows it, MP4 files of each quality in that
//! playlist. Italy-only programmes answer GEO_BLOCKED from elsewhere; DRM'd ones DRM_PROTECTED.

use crate::extract::util::{date_from_unix, host, html_unescape, jstr, parse_duration, path_parts, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn uuid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})(?:-[^/]*)?\.(?:html|json)$").unwrap())
}

enum Kind {
    /// A RaiPlay item: the URL of its JSON.
    Play(String),
    /// A rainews.it / raicultura.it page with a `<rai*-player data='...'>` player.
    Page,
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let path = url::Url::parse(url).ok()?.path().to_string();
    match h.as_str() {
        "raiplay.it" => {
            let p = path_parts(url);
            if p.first().map(String::as_str) == Some("dirette") && p.len() == 2 {
                let ch = p[1].trim_end_matches(".html").trim_end_matches(".json");
                return Some(Kind::Play(format!("https://www.raiplay.it/dirette/{ch}.json")));
            }
            uuid_re().is_match(&path).then(|| {
                let base = path.trim_end_matches(".html").trim_end_matches(".json");
                Kind::Play(format!("https://www.raiplay.it{base}.json"))
            })
        }
        "rainews.it" | "raicultura.it" if !path.starts_with("/articoli") && uuid_re().is_match(&path) => Some(Kind::Page),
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

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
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
            let data: Value = re
                .captures(&html)
                .and_then(|c| serde_json::from_str(&html_unescape(&c[1])).ok())
                .ok_or_else(|| ExtractError::unavailable("RAI: no player on this page"))?;
            let relinker = jstr(&data, &["mediapolis"]).or_else(|| jstr(&data, &["content_url"]))
                .ok_or_else(|| ExtractError::unavailable("RAI: no video in this page's player"))?;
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
        assert!(kind("https://www.raiplay.it/programmi/portaaporta").is_none());
        let xml = "<Mediapolis>\n\t<url type=\"content\">\n\t\t<![CDATA[https://vod.rai/x/31115511_,1800,2400/playlist.m3u8?h=1]]>\n\t</url>\n\t<url type=\"bumper\"></url>\n\t<is_live>N</is_live>\n\t<geoprotection>N</geoprotection>\n\t<duration>00:02:45</duration>\n\t<license_url>\n\t\t<![CDATA[{}]]>\n\t</license_url></Mediapolis>";
        let r = parse_relinker(xml);
        assert_eq!(r.url.as_deref(), Some("https://vod.rai/x/31115511_,1800,2400/playlist.m3u8?h=1"));
        assert_eq!((r.is_live, r.duration, r.drm, r.geo), (false, Some(165.0), false, false));
        assert_eq!(playlist_qualities(r.url.as_deref().unwrap()), vec![1800, 2400]);
        assert_eq!(rai_time("18-12-2026", "09:59"), crate::extract::util::unix_from_iso("2026-12-18T08:59:00Z"));
    }
}
