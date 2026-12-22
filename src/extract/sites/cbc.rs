//! CBC player videos (`cbc.ca/player/play/video/<id>`, `cbc.ca/player/play/<id>`,
//! `cbc.ca/i/caffeine/syndicate/?mediaId=<id>`): the clip's data in the player page's initial state, and its
//! streams from Radio-Canada's media validation service (a signed HLS manifest, and the MP4 next to its best
//! rendition when CBC keeps one). CBC Gem (sign-in and DRM) is not covered.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_at, path_parts, query_param, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    if host(url) != "cbc.ca" {
        return None;
    }
    let p = path_parts(url);
    let id = match (p.first().map(String::as_str), p.get(1).map(String::as_str)) {
        (Some("player"), Some("play")) => match p.get(2).map(String::as_str) {
            Some("video" | "audio") => p.get(3)?.clone(),
            Some(id) => id.to_string(),
            None => return None,
        },
        (Some("i"), Some("caffeine")) => query_param(url, "mediaId")?,
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c == '.')).then_some(id)
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// `window.__INITIAL_STATE__ = {...}` with the JavaScript-only `undefined` values made `null`.
fn initial_state(html: &str) -> Option<Value> {
    let start = html.find("window.__INITIAL_STATE__")? + "window.__INITIAL_STATE__".len();
    let tail = &html[start..];
    let end = tail.find("</script>").unwrap_or(tail.len());
    let fixed = Regex::new(r"([:\[,])undefined\b").ok()?.replace_all(&tail[..end], "${1}null").into_owned();
    json_at(&fixed, 0)
}

/// The MP4 file CBC sometimes keeps next to the best rendition of an HLS master playlist:
/// `.../hdntl=.../<name>_2500kbps.m3u8` → `.../<name>_2500kbps.mp4`.
/// Returns the file's URL with the rendition's (width, height, kbit/s).
fn mp4_beside_best(master: &str, master_url: &str) -> Option<(String, Option<(u32, u32)>, f64)> {
    let lines: Vec<&str> = master.lines().collect();
    let bw = Regex::new(r"BANDWIDTH=(\d+)").ok()?;
    let res = Regex::new(r"RESOLUTION=(\d+)x(\d+)").ok()?;
    let mut best: Option<(u64, String, Option<(u32, u32)>)> = None;
    for (i, l) in lines.iter().enumerate() {
        let (Some(c), Some(next)) = (bw.captures(l).filter(|_| l.starts_with("#EXT-X-STREAM-INF")), lines.get(i + 1)) else { continue };
        let b: u64 = c[1].parse().unwrap_or(0);
        let wh = res.captures(l).and_then(|r| Some((r[1].parse().ok()?, r[2].parse().ok()?)));
        if best.as_ref().is_none_or(|(bb, _, _)| b > *bb) {
            best = Some((b, url_join(master_url, next.trim()), wh));
        }
    }
    let (b, variant, wh) = best?;
    let at = variant.find("hdntl=")?;
    let base = &variant[..at];
    if base.contains("/live/") {
        return None;
    }
    let name = variant.split(['?', '#']).next()?.rsplit('/').next()?;
    let stem = name.strip_suffix(".m3u8")?;
    Some((format!("{base}{stem}.mp4"), wh, b as f64 / 1000.0))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://www.cbc.ca/player/play/{id}");
    let (_, html) = http.get_text(&page_url, &[]).await?;
    let state = initial_state(&html).ok_or_else(|| ExtractError::parse("CBC: no player data in the page"))?;
    let clip = &state["video"]["currentClip"];
    if !clip.is_object() {
        return Err(ExtractError::unavailable("CBC: no video at this address"));
    }
    let media = &clip["media"];
    if media["hasDRM"].as_bool() == Some(true) {
        return Err(ExtractError::drm("CBC"));
    }
    let live = jstr(media, &["streamType"]).as_deref() == Some("Live");
    let mut formats = Vec::new();
    let mut last_error = None;
    for a in media["assets"].as_array().into_iter().flatten() {
        let (Some(key), Some(kind)) = (jstr(a, &["key"]), jstr(a, &["type"])) else { continue };
        if kind != "medianet" || key.contains("subtitlesInManifest=true") && media["assets"].as_array().is_some_and(|l| l.len() > 1) {
            continue;
        }
        let d: Value = http.get_json(&key, &[]).await?;
        let Some(u) = jstr(&d, &["url"]) else {
            last_error = jstr(&d, &["message"]);
            continue;
        };
        let param = |name: &str| {
            d["params"].as_array().into_iter().flatten().find(|p| p["name"].as_str() == Some(name)).and_then(|p| jstr(p, &["value"]))
        };
        let ctype = param("contentType").unwrap_or_default().to_ascii_lowercase();
        if ctype.contains("mpegurl") || u.contains(".m3u8") {
            if !live {
                if let Ok((final_url, master)) = http.get_text(&u, &[]).await {
                    if let Some((mp4, wh, tbr)) = mp4_beside_best(&master, &final_url) {
                        if http.probe(&mp4, &[("Range", "bytes=0-0")]).await.is_ok() {
                            let mut f = Format::http("https-mp4", &mp4, "mp4");
                            f.width = wh.map(|w| w.0);
                            f.height = wh.map(|w| w.1);
                            f.tbr = Some(tbr);
                            // One file with picture and sound; the HLS ladder keeps its sound apart (MPEG-TS video
                            // plus raw AAC), which dx can't join.
                            f.preference = Some(1);
                            formats.push(f);
                        }
                    }
                }
            }
            formats.push(Format::hls("hls", &u));
        } else {
            let ext = crate::extract::util::mime_ext(&format!("video/{ctype}")).unwrap_or("mp4");
            let mut f = Format::http(ext, &u, ext);
            if param("mediaType").as_deref() == Some("audio") {
                f = f.audio_only(ext);
            }
            formats.push(f);
        }
    }
    if formats.is_empty() {
        let msg = last_error.unwrap_or_else(|| "no streams for this video".into());
        if msg.to_ascii_lowercase().contains("geo") || msg.to_ascii_lowercase().contains("canada") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("CBC: {msg} (try --proxy)")));
        }
        return Err(ExtractError::unavailable(format!("CBC: {msg}")));
    }
    let mut subtitles: std::collections::BTreeMap<String, Vec<Subtitle>> = std::collections::BTreeMap::new();
    for t in media["textTracks"].as_array().into_iter().flatten() {
        let Some(src) = jstr(t, &["src"]) else { continue };
        let ext = if src.contains(".vtt") { "vtt" } else if src.contains(".srt") { "srt" } else { "vtt" };
        subtitles.entry(jstr(t, &["language"]).unwrap_or_else(|| "und".into())).or_default().push(Subtitle { url: src, ext: ext.into(), name: jstr(t, &["label"]) });
    }
    let ts = jnum(clip, &["publishedAt"]).map(|ms| (ms / 1000.0) as i64);
    let thumb = jstr(clip, &["image", "url"]).map(|u| u.split('?').next().unwrap_or(&u).to_string());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(clip, &["title"]).unwrap_or(id.clone()),
        extractor: "cbc".into(),
        webpage_url: page_url,
        description: jstr(clip, &["description"]).map(|d| d.trim().to_string()),
        channel: jstr(clip, &["showName"]),
        duration: if live { None } else { jnum(media, &["duration"]) },
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(live),
        tags: clip["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect(),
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
    fn ids_state_and_mp4() {
        assert_eq!(video_id("https://www.cbc.ca/player/play/video/9.7468351").as_deref(), Some("9.7468351"));
        assert_eq!(video_id("https://www.cbc.ca/player/play/2683190193").as_deref(), Some("2683190193"));
        assert_eq!(video_id("https://www.cbc.ca/i/caffeine/syndicate/?mediaId=2655402169").as_deref(), Some("2655402169"));
        assert_eq!(video_id("https://www.cbc.ca/player/news"), None);
        let s = initial_state(r#"<script>window.__INITIAL_STATE__ = {"page":{"a":undefined,"b":[undefined,1]},"video":{"x":"undefined"}};</script>"#).unwrap();
        assert_eq!(s["page"]["a"], Value::Null);
        assert_eq!(s["video"]["x"], "undefined");
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000\nhdntl=exp=1~hmac=2/a_800kbps.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=3073299\nhdntl=exp=1~hmac=2/a_2500kbps.m3u8\n";
        let (u, _, tbr) = mp4_beside_best(master, "https://cbchls.akamaized.net/delivery/news/x/master.m3u8?hdnts=1").unwrap();
        assert_eq!((u.as_str(), tbr), ("https://cbchls.akamaized.net/delivery/news/x/a_2500kbps.mp4", 3073.299));
    }
}
