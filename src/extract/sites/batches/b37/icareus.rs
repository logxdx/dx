//! Icareus Suite video portals (Helsinki Kanava, Asahi TV, Hyvinvointi TV, Inez, Permanto, minifiddlers,
//! `suite.icareus.com`): `<site>/.../player/...?assetId=<n>` (or `eventId=` for recorded live events). The page's
//! `_icareus` settings carry the asset, organisation and a token for the publishing API's playback links (MP4
//! renditions, HLS, audio); the page's JSON-LD, the API's `getAsset` answer or the event block give the metadata.

use super::common::{re, search, text_by_class};
use crate::extract::util::{date_from_unix, jnum, json_ld, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const DOMAINS: &str = r"asahitv\.fi|helsinkikanava\.fi|hyvinvointitv\.fi|inez\.fi|permanto\.fi|suite\.icareus\.com|videos\.minifiddlers\.org";

/// (site base, asset or event id).
fn parse(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let r = re(&RE, &format!(r"^(https?://(?:www\.)?(?:{DOMAINS}))/[^?#]+/player/[^?#]+\?(?:[^#]+&)?(?:assetId|eventId)=(\d+)"));
    r.captures(url).map(|c| (c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// kbit/s from a rendition name (`HD 720p, 1280x720 (2048kbps)`, `(128 k)`).
fn bitrate(name: &str) -> Option<f64> {
    search(name, &[r"(?i)\b(\d+(?:\.\d+)?)\s*kbps\b", r"\((\d+)\s*k\)"]).and_then(|b| b.parse().ok())
}

/// (width, height) from a rendition name (`1280x720`, else `720p`).
fn resolution(name: &str) -> (Option<u32>, Option<u32>) {
    static WXH: OnceLock<regex::Regex> = OnceLock::new();
    static P: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&WXH, r"\b(\d+)[xX×](\d+)\b").captures(name) {
        return (c[1].parse().ok(), c[2].parse().ok());
    }
    (None, re(&P, r"(?i)\b(\d+)[pi]\b").captures(name).and_then(|c| c[1].parse().ok()))
}

/// Formats and subtitles of a `getAssetPlaybackUrls` answer.
fn playback(assets: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    for item in assets["audio_urls"].as_array().into_iter().flatten() {
        let Some(u) = jstr(item, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let name = jstr(item, &["name"]).unwrap_or_default();
        let mut f = Format::http("audio", &u, &url_ext(&u).unwrap_or_else(|| "m4a".into()));
        f.vcodec = Some("none".into());
        f.tbr = search(&name, &[r"\((\d+)\s*k\)"]).and_then(|b| b.parse().ok());
        f.format_note = Some(name).filter(|n| !n.is_empty());
        formats.push(f);
    }
    for item in assets["urls"].as_array().into_iter().flatten() {
        let Some(u) = jstr(item, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if url_ext(&u).as_deref() == Some("m3u8") {
            formats.push(Format::hls("hls", &u));
            continue;
        }
        let name = jstr(item, &["name"]).unwrap_or_default();
        let id = match &item["id"] {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => format!("http-{}", formats.len()),
        };
        let mut f = Format::http(&id, &u, &url_ext(&u).unwrap_or_else(|| "mp4".into()));
        f.tbr = bitrate(&name);
        (f.width, f.height) = resolution(&name);
        f.format_note = Some(name).filter(|n| !n.is_empty());
        formats.push(f);
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in assets["subtitles"].as_array().into_iter().flatten() {
        let (Some(desc), Some(u)) = (s[1].as_str(), s[2].as_str().filter(|u| u.starts_with("http"))) else { continue };
        let lang = desc.split(' ').next().unwrap_or("").trim_end_matches(':').to_string();
        subtitles.entry(lang).or_default().push(Subtitle { url: u.to_string(), ext: url_ext(u).unwrap_or_else(|| "vtt".into()), name: None });
    }
    (formats, subtitles)
}

#[derive(Default)]
struct Info {
    title: Option<String>,
    description: Option<String>,
    timestamp: Option<i64>,
    duration: Option<f64>,
    thumbnail: Option<String>,
}

fn info_from_ld(html: &str) -> Option<Info> {
    let ld = json_ld(html).into_iter().find(|v| v["@type"] == "VideoObject")?;
    Some(Info {
        title: jstr(&ld, &["name"]),
        description: jstr(&ld, &["description"]),
        timestamp: jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d)),
        duration: jstr(&ld, &["duration"]).and_then(|d| crate::extract::util::parse_duration(&d)),
        thumbnail: jstr(&ld, &["thumbnailUrl"]).filter(|u| u.starts_with("http")),
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, _) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let var = |name: &str| search(&html, &[&format!(r"_icareus\['{name}'\]\s*=\s*'([0-9a-f]+)'")]);
    let id = var("itemId").ok_or_else(|| ExtractError::unavailable("Icareus: no video on this page (removed, or the portal has moved)"))?;
    let org = var("organizationId").ok_or_else(|| ExtractError::parse("Icareus: no organization id"))?;
    let token = var("token").ok_or_else(|| ExtractError::parse("Icareus: no player token"))?;
    let api = search(&html, &[r#"var\s+publishingServiceURL\s*=\s*"(http[^"]+)";"#]).ok_or_else(|| ExtractError::parse("Icareus: no publishing API link"))?;
    let body = http
        .post_form(&api, &[("version", "03"), ("action", "getAssetPlaybackUrls"), ("organizationId", &org), ("assetId", &id), ("token", &token)], &[])
        .await?;
    let assets: Value = serde_json::from_str(body.trim()).map_err(|_| ExtractError::parse("Icareus: the playback API did not answer JSON"))?;
    let (formats, subtitles) = playback(&assets);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Icareus: no playable stream for this video"));
    }

    let mut info = info_from_ld(&html);
    if info.is_none() {
        if let Some(tok) = search(&html, &[r#"(?s)data\s*:\s*\{action:"getAsset".*?token:'([a-f0-9]+)'\}"#]) {
            let form = [
                ("version", "03"), ("action", "getAsset"), ("organizationId", org.as_str()), ("assetId", id.as_str()),
                ("languageId", "en_US"), ("userId", "0"), ("token", tok.as_str()),
            ];
            let md: Value = match http.post_form(&format!("{base}/icareus-suite-api-portlet/publishing"), &form, &[]).await {
                Ok(b) => serde_json::from_str(b.trim()).unwrap_or_default(),
                Err(_) => Value::Null,
            };
            info = Some(Info {
                title: jstr(&md, &["name"]),
                description: jstr(&md, &["description"]),
                timestamp: jnum(&md, &["date"]).map(|d| (d / 1000.0) as i64),
                duration: jnum(&md, &["duration"]),
                thumbnail: jstr(&md, &["thumbnailMedium"]).filter(|u| u.starts_with("http")),
            });
        } else if let Some(title) = text_by_class(&html, "unpublished-info-item future-event-title") {
            // A recorded live event.
            info = Some(Info {
                title: Some(title),
                description: text_by_class(&html, "unpublished-info-item future-event-description"),
                timestamp: search(&html, &[r"var startEvent\s*=\s*(\d+);"]).and_then(|t| t.parse::<i64>().ok()).map(|t| t / 1000),
                ..Default::default()
            });
        }
    }
    let info = info.unwrap_or_default();
    let thumb = info.thumbnail.clone().or_else(|| jstr(&assets, &["thumbnail"]).filter(|u| u.starts_with("http")));
    Ok(Extracted::Video(Media {
        title: info.title.filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone()),
        extractor: "Icareus".into(),
        webpage_url: url.to_string(),
        description: info.description.map(|d| super::common::clean_html(&d)),
        timestamp: info.timestamp,
        upload_date: info.timestamp.map(date_from_unix),
        duration: info.duration,
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), ..Default::default() }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        id,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(
            parse("https://www.helsinkikanava.fi/fi_FI/web/helsinkikanava/player/vod?assetId=68021894"),
            Some(("https://www.helsinkikanava.fi".into(), "68021894".into()))
        );
        assert!(matches("https://www.helsinkikanava.fi/fi/web/helsinkikanava/player/event/view?eventId=76241489"));
        assert!(matches("https://videos.minifiddlers.org/web/international-minifiddlers/player/vod?assetId=1982759"));
        assert!(matches("https://suite.icareus.com/fi/web/westend-indians/player/vod?x=1&assetId=47567389"));
        assert!(!matches("https://www.helsinkikanava.fi/fi/video/details/68021894"));
    }

    #[test]
    fn parse_playback() {
        let a = json!({"urls": [{"id": 300050, "name": "HD 720p, 1280x720 (2048kbps)", "url": "https://cdn/41758.mp4/1.0.mp4?o=1"},
            {"id": 1, "name": "hls", "url": "https://cdn/x/index.m3u8"}],
            "audio_urls": [{"name": "Audio (128 k)", "url": "https://cdn/a.m4a"}],
            "subtitles": [[1, "fi: Suomi", "https://cdn/s.vtt"]]});
        let (f, s) = playback(&a);
        assert_eq!(f.len(), 3);
        assert_eq!((f[0].format_id.as_str(), f[0].tbr), ("audio", Some(128.0)));
        assert_eq!((f[1].width, f[1].height, f[1].tbr), (Some(1280), Some(720), Some(2048.0)));
        assert_eq!(f[2].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(s["fi"][0].url, "https://cdn/s.vtt");
    }
}
