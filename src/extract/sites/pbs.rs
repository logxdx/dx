//! PBS: video pages (`pbs.org/video/<slug>/`), PBS News Hour and WGBH pages with an embedded player, and the players
//! themselves (`player.pbs.org/{widget/partnerplayer,portalplayer,viralplayer}/<id>`). The player page's
//! `videoBridge` data lists the encodings; each resolves through PBS's redirect service to an HLS playlist or an MP4
//! file. Captions come as WebVTT, SRT and DFXP. Most full programmes play only in the US.

use crate::extract::util::{host, html_unescape, jnum, jstr, json_at, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    match h.as_str() {
        "player.pbs.org" => player_id(url).is_some(),
        "video.pbs.org" => p.first().map(String::as_str) == Some("video") && p.len() >= 2,
        "pbs.org" => matches!(p.first().map(String::as_str), Some("video" | "newshour" | "wgbh")) && p.len() >= 2,
        _ => false,
    }
}

fn player_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?:player|video)\.pbs\.org/(?:widget/partnerplayer|portalplayer|viralplayer|video)/(\d+)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

/// The media id a PBS page's player plays.
fn page_media_id(html: &str) -> Option<String> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            r#"videoTPMediaId\\?"\s*:\s*\\?"(\d+)"#,
            r#"<iframe[^>]+\bsrc=["'](?:https?:)?//(?:video|player)\.pbs\.org/widget/partnerplayer/(\d+)"#,
            r#"<div[^>]+\bdata-cove-id=["'](\d+)"#,
            r#"<section[^>]+data-coveid="(\d+)""#,
            r#"\sclass="passportcoveplayer"[^>]*\sdata-media="(\d+)"#,
            r#"<input type="hidden" id="pbs_video_id_[0-9]+" value="([0-9]+)"/>"#,
            r#"\bhttps?://player\.pbs\.org/[\w/-]+player/(\d+)"#,
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    res.iter().find_map(|re| re.captures(html).map(|c| c[1].to_string()))
}

/// The `window.videoBridge = {...}` (or older `PBS.videoData = {...}`) object of a player page.
fn video_bridge(html: &str) -> Option<Value> {
    for marker in ["window.videoBridge", "PBS.videoData"] {
        if let Some(i) = html.find(marker) {
            let rest = &html[i + marker.len()..];
            let eq = rest.find('=')?;
            if let Some(v) = json_at(rest, eq + 1) {
                return Some(v);
            }
        }
    }
    None
}

fn encodings(info: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in ["recommended_encoding", "alternate_encoding"] {
        if let Some(u) = jstr(&info[k], &["url"]) {
            out.push(u);
        }
    }
    for e in info["encodings"].as_array().into_iter().flatten() {
        if let Some(u) = e.as_str().filter(|u| u.starts_with("http")) {
            out.push(u.to_string());
        }
    }
    out.dedup();
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, page_desc) = match player_id(url) {
        Some(id) => (id, None),
        None => {
            let (_, html) = http.get_text(url, &[]).await?;
            let id = page_media_id(&html).ok_or_else(|| ExtractError::unavailable("PBS: no video on this page"))?;
            (id, meta(&html, &["og:description", "description"]))
        }
    };
    let mut info = Value::Null;
    let mut urls: Vec<String> = Vec::new();
    let mut not_available = false;
    for page in ["widget/partnerplayer", "portalplayer"] {
        let Ok((_, html)) = http.get_text(&format!("https://player.pbs.org/{page}/{id}/"), &[]).await else { continue };
        match video_bridge(&html) {
            Some(v) => {
                for u in encodings(&v) {
                    if !urls.contains(&u) {
                        urls.push(u);
                    }
                }
                if info.is_null() {
                    info = v;
                }
            }
            None => not_available |= html.contains("video-error"),
        }
    }
    if info.is_null() {
        let why = if not_available { "PBS: this video is not available here (PBS shows most programmes only in the US)" } else { "PBS: no player data" };
        return Err(ExtractError::unavailable(why));
    }
    if info["has_drm"].as_bool() == Some(true) && urls.is_empty() {
        return Err(ExtractError::drm("PBS"));
    }
    let mut formats = Vec::new();
    for (n, u) in urls.iter().enumerate() {
        let r = http.get_json(&format!("{u}?format=json"), &[]).await?;
        if jstr(&r, &["status"]).as_deref() == Some("error") {
            let code = jnum(&r, &["http_code"]).unwrap_or(0.0) as u32;
            let msg = jstr(&r, &["message"]).unwrap_or_else(|| "not available".into());
            return Err(match code {
                403 => ExtractError::new("GEO_BLOCKED", "PBS: this video is not available in your region (try --proxy)"),
                410 => ExtractError::unavailable("PBS: this video has expired"),
                _ => ExtractError::unavailable(format!("PBS: {msg}")),
            });
        }
        let Some(file) = jstr(&r, &["url"]) else { continue };
        let path = file.split('?').next().unwrap_or(&file);
        if path.ends_with(".m3u8") {
            formats.push(Format::hls("hls", &file));
        } else {
            let mut f = Format::http(&format!("http-{n}"), &file, "mp4");
            static RES: OnceLock<Regex> = OnceLock::new();
            let re = RES.get_or_init(|| Regex::new(r"-(\d+)p-(\d+)k\.mp4$").unwrap());
            if let Some(c) = re.captures(path) {
                f.height = c[1].parse().ok();
                f.tbr = c[2].parse().ok();
                f.format_id = format!("http-{}p", &c[1]);
            }
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("PBS: no streams for this video"));
    }
    let mut subtitles: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    if let Some(cc) = info["cc"].as_object() {
        for (kind, u) in cc {
            let Some(u) = u.as_str() else { continue };
            let ext = match kind.as_str() {
                "WebVTT" => "vtt",
                "SRT" => "srt",
                "DFXP" => "ttml",
                _ => continue,
            };
            subtitles.entry("en".into()).or_default().push(Subtitle { url: u.into(), ext: ext.into(), name: None });
        }
    }
    let raw_title = jstr(&info, &["title"]).unwrap_or(id.clone());
    let title = match jstr(&info, &["program", "title"]) {
        Some(p) => {
            let rest = raw_title.strip_prefix(&p).map(|r| r.trim_start_matches([' ', '-', ':'])).unwrap_or(&raw_title);
            format!("{p} - {rest}")
        }
        None => raw_title,
    };
    let thumb = jstr(&info, &["image_url"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: html_unescape(&title),
        extractor: "pbs".into(),
        webpage_url: url.to_string(),
        description: jstr(&info, &["long_description"]).or_else(|| jstr(&info, &["short_description"])).or(page_desc),
        channel: jstr(&info, &["program", "title"]),
        duration: jnum(&info, &["duration"]),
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
    fn links_and_data() {
        assert!(matches("https://www.pbs.org/newshour/show/amy-walter-and-jasmine-wright-on-johnsons-record-as-speaker"));
        assert!(matches("https://player.pbs.org/widget/partnerplayer/3116272447/"));
        assert!(!matches("https://www.pbs.org/"));
        assert_eq!(page_media_id(r#"<iframe src="https://player.pbs.org/widget/partnerplayer/3116272447/?start=0">"#).as_deref(), Some("3116272447"));
        assert_eq!(page_media_id(r#"{\"videoTPMediaId\":\"2365671522\"}"#).as_deref(), Some("2365671522"));
        let v = video_bridge("<script>window.videoBridge = {\"title\":\"x\",\"encodings\":[\"https://urs.pbs.org/redirect/a/\"]};</script>").unwrap();
        assert_eq!(encodings(&v), vec!["https://urs.pbs.org/redirect/a/"]);
    }
}
