//! 3Q SDN player (`playout.3qsdn.com/<uuid>`): the player config's DASH, HLS and progressive sources, subtitles and
//! metadata, live or on demand. A 401 (the player's country check) answers GEO_BLOCKED.

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"(?i)^https?://playout\.3qsdn\.com/([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn parse(config: &Value, id: &str, url: &str) -> Result<Media> {
    let live = jstr(config, &["streamContent"]).as_deref() == Some("live");
    let aspect = jnum(config, &["aspect"]);
    let mut formats = Vec::new();
    let sources = &config["sources"];
    if let Some(u) = jstr(sources, &["dash"]) {
        formats.push(Format::dash("mpd", &u));
    }
    if let Some(u) = jstr(sources, &["hls"]) {
        formats.push(Format::hls("hls", &u));
    }
    for s in sources["progressive"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = url_ext(&src).unwrap_or_else(|| "mp4".into());
        let height = jnum(s, &["height"]).map(|h| h as u32);
        let id = match height {
            Some(h) if h > 0 => format!("http-{ext}-{h}p"),
            _ => format!("http-{ext}"),
        };
        let mut f = Format::http(&id, &src, &ext);
        if height == Some(0) {
            f.vcodec = Some("none".into());
        } else {
            f.height = height;
            f.width = match (height, aspect) {
                (Some(h), Some(a)) => Some((h as f64 * a) as u32),
                _ => None,
            };
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("3Q SDN: the player has no stream for this video"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in config["subtitles"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]) else { continue };
        let lang = jstr(s, &["label"]).unwrap_or_else(|| "eng".into());
        let ext = url_ext(&src).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: src, ext, name: None });
    }
    let ts = jstr(config, &["upload_date"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(config, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "3qsdn".into(),
        webpage_url: url.to_string(),
        description: jstr(config, &["description"]),
        thumbnail: jstr(config, &["poster"]),
        duration: jnum(config, &["vlength"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(live),
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://playout.3qsdn.com/config/{id}");
    let (status, config) = http.get_json_status(&api, &[]).await.map_err(|e| match e.code {
        "HTTP_STATUS" if e.message.contains(" 401") => ExtractError::new("GEO_BLOCKED", "3Q SDN: this video is not available in your country"),
        _ => e,
    })?;
    match status {
        401 => return Err(ExtractError::new("GEO_BLOCKED", "3Q SDN: this video is not available in your country")),
        404 => return Err(ExtractError::unavailable("3Q SDN: no such video")),
        s if s >= 400 => return Err(ExtractError::new("HTTP_STATUS", format!("3Q SDN answered {s}"))),
        _ => {}
    }
    Ok(Extracted::Video(parse(&config, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://playout.3qsdn.com/7201c779-6b3c-11e7-a40e-002590c750be").as_deref(), Some("7201c779-6b3c-11e7-a40e-002590c750be"));
        assert!(matches("http://playout.3qsdn.com/0280d6b9-1215-11e6-b427-0cc47a188158?protocol=http"));
        assert!(matches("https://playout.3qsdn.com/d755d94b-4ab9-11e3-9162-0025907ad44f?js=true"));
        assert!(!matches("https://playout.3qsdn.com/config/7201c779"));
    }

    #[test]
    fn config() {
        let c = serde_json::json!({"title": "Video Ads", "description": "Video Ads Demo", "streamContent": "demand", "aspect": 2.0,
            "vlength": 888.032, "upload_date": "2017-07-17T23:40:03+00:00",
            "sources": {"hls": "https://s/manifest.m3u8", "dash": null, "progressive": [{"src": "https://s/6.mp4", "height": 144}]},
            "subtitles": [{"label": "en-US", "src": "https://s/672975_3.srt"}]});
        let m = parse(&c, "7201", "https://u").unwrap();
        assert_eq!(m.formats.len(), 2);
        assert_eq!((m.formats[1].format_id.as_str(), m.formats[1].width), ("http-mp4-144p", Some(288)));
        assert_eq!(m.timestamp, Some(1500334803));
        assert_eq!(m.is_live, Some(false));
        assert_eq!(m.subtitles["en-US"][0].ext, "srt");
    }
}
