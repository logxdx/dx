//! MainStreaming player embeds (`[webtools-]<customer>.msvdn.net/{embed,amp_embed,content}/<id>`): on-demand videos
//! (HLS, DASH and the original MP4), live channels and playlists, from the webtools content API.

use super::common::search;
use crate::extract::util::{host, jstr, parse_duration, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

/// (host as given, content id)
fn parts(url: &str) -> Option<(String, String)> {
    let h = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if !h.ends_with(".msvdn.net") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [k, id, ..] if matches!(k.as_str(), "embed" | "amp_embed" | "content") && !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || c == '_') => {
            Some((h, id.clone()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// `webtools-<customer>.msvdn.net` for any spelling of the customer host.
fn webtools_host(h: &str) -> String {
    let h = h.strip_prefix("webtools").unwrap_or(h);
    let h = h.strip_prefix('-').unwrap_or(h);
    if h.starts_with('.') || h == "msvdn.net" {
        format!("webtools{}", if h.starts_with('.') { h.to_string() } else { format!(".{h}") })
    } else {
        format!("webtools-{h}")
    }
}

fn playlist(info: &Value, host: &str, id: &str) -> Playlist {
    Playlist {
        id: id.to_string(),
        title: jstr(info, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "MainStreaming".into(),
        webpage_url: format!("https://{host}/embed/{id}"),
        uploader: None,
        entries: info["playlistContents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let cid = jstr(e, &["contentID"])?;
                Some(Entry {
                    url: format!("https://{host}/embed/{cid}"),
                    title: jstr(e, &["title"]),
                    duration: jstr(e, &["duration"]).and_then(|d| parse_duration(&d)),
                    id: Some(cid),
                    uploader: None,
                })
            })
            .collect(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (h, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let wt = webtools_host(&h);
    let api = http.get_json(&format!("https://{wt}/api/v2/content/{id}"), &[]).await.ok();
    let mut info = api.as_ref().map(|a| a["playerContentInfo"].clone()).filter(Value::is_object);
    if info.is_none() {
        // The player page's own config.
        let (_, page) = http.get_text(url, &[]).await?;
        info = search(r"(?s)config\s*=\s*(\{.+?\})\s*;", &page)
            .and_then(|c| serde_json::from_str::<Value>(&c).ok())
            .map(|c| c["contentInfo"].clone())
            .filter(Value::is_object);
    }
    let info = info.ok_or_else(|| ExtractError::unavailable("MainStreaming: no such content"))?;
    let host = jstr(&info, &["host"]).unwrap_or_else(|| h.trim_start_matches("webtools-").to_string());
    let id = jstr(&info, &["contentID"]).unwrap_or(id);
    if info["drmEnabled"].as_bool() == Some(true) {
        return Err(ExtractError::drm("MainStreaming"));
    }
    let mut formats = Vec::new();
    let mut is_live = false;
    let base = match info["contentType"].as_i64() {
        Some(20) => {
            let src = jstr(&info, &["liveSourceID"]).ok_or_else(|| ExtractError::parse("MainStreaming: live content without a source"))?;
            let dvr = if info["playerSettings"]["dvrEnabled"].as_bool() == Some(true) { "?DVR" } else { "" };
            is_live = true;
            let hb = http.get_json(&format!("https://{wt}/api/v2/heartbeat/{id}"), &[]).await.unwrap_or(Value::Null);
            if hb["heartBeatUp"].as_bool() == Some(false) {
                return Err(ExtractError::unavailable(format!(
                    "MainStreaming said: {}",
                    jstr(&hb, &["responseMessage"]).unwrap_or_else(|| "the live stream is offline".into())
                )));
            }
            (format!("https://{host}/live/{src}/{id}/"), dvr.to_string())
        }
        Some(31) => return Ok(Extracted::Playlist(playlist(&info, &host, &id))),
        Some(10) => {
            let mut f = Format::http("original", &format!("https://{host}/vod/{id}/original.mp4"), "mp4");
            f.format_note = Some("original".into());
            f.preference = Some(1);
            formats.push(f);
            (format!("https://{host}/vod/{id}/"), String::new())
        }
        other => return Err(ExtractError::new("EXTRACTOR_FAILED", format!("MainStreaming: unknown content type {other:?}"))),
    };
    formats.push(Format::hls("hls", &format!("{}playlist.m3u8{}", base.0, base.1)));
    formats.push(Format::dash("dash", &format!("{}manifest.mpd{}", base.0, base.1)));
    Ok(Extracted::Video(Media {
        title: jstr(&info, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.clone()),
        webpage_url: format!("https://{host}/embed/{id}"),
        id,
        extractor: "MainStreaming".into(),
        description: jstr(&info, &["longDescription"]).or_else(|| jstr(&info, &["shortDescription"])),
        duration: jstr(&info, &["duration"]).and_then(|d| parse_duration(&d)),
        is_live: Some(is_live),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            parts("https://webtools-e18da6642b684f8aa9ae449862783a56.msvdn.net/embed/53EN6GxbWaJC"),
            Some(("webtools-e18da6642b684f8aa9ae449862783a56.msvdn.net".into(), "53EN6GxbWaJC".into()))
        );
        assert!(matches("https://f5842579ff984c1c98d63b8d789673eb.msvdn.net/embed/MfuWmzL2lGkA?autoplay=false&T=1635860445"));
        assert!(matches("https://webtools.msvdn.net/embed/MfuWmzL2lGkA"));
        assert!(matches("https://859c1818ed614cc5b0047439470927b0.msvdn.net/amp_embed/tDoFkZD3T1Lw"));
        assert!(matches("https://859c1818ed614cc5b0047439470927b0.msvdn.net/content/tDoFkZD3T1Lw#"));
        assert!(!matches("https://859c1818ed614cc5b0047439470927b0.msvdn.net/vod/x/playlist.m3u8"));
        assert_eq!(webtools_host("f58.msvdn.net"), "webtools-f58.msvdn.net");
        assert_eq!(webtools_host("webtools-f58.msvdn.net"), "webtools-f58.msvdn.net");
        assert_eq!(webtools_host("webtools.msvdn.net"), "webtools.msvdn.net");
    }

    #[test]
    fn list() {
        let info = serde_json::json!({"title": "Playlist homepage", "contentType": 31,
            "playlistContents": [{"title": "a", "contentID": "KIju", "duration": "00:01:07.5830000"}]});
        let p = playlist(&info, "e18.msvdn.net", "WDAF");
        assert_eq!(p.entries[0].url, "https://e18.msvdn.net/embed/KIju");
        assert!((p.entries[0].duration.unwrap() - 67.583).abs() < 1e-6);
    }
}
