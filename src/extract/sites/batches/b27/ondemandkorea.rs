//! OnDemandKorea (`ondemandkorea.com/[en/]player/vod/<program>?contentId=<id>`): the playback API gives the HLS
//! streams (a 1080p variant tried first where the link names 720p), subtitles and metadata; programs
//! (`/player/vod/<program>`) page through their episodes. US and Canada only; yt-dlp's trick of unwrapping the
//! geo-redirect link is not used.

use super::common::{cap, rand_u64};
use crate::extract::util::{jnum, jstr, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;

const API: &str = "https://odkmedia.io/odx/api/v3";
const HDR: [(&str, &str); 1] = [("service-name", "odk")];

fn content_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?ondemandkorea\.com/(?:en/)?player/vod/[a-z0-9-]+\?(?:[^#]+&)?contentId=(\d+)", url, "")
}

fn program_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?ondemandkorea\.com/(?:en/)?player/vod/([a-z0-9-]+)(?:$|#)", url, "")
}

pub fn matches(url: &str) -> bool {
    content_id(url).is_some() || program_id(url).is_some()
}

fn did() -> String {
    let h = format!("{:016x}{:016x}", rand_u64(), rand_u64());
    format!("{}-{}-4{}-a{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// The HLS links of the playback answer (`sources` and `manifest` lists).
fn links(r: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["sources", "manifest"] {
        for s in r[key].as_array().into_iter().flatten() {
            if let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(pid) = content_id(url).is_none().then(|| program_id(url)).flatten() {
        return program(http, url, &pid).await;
    }
    let id = content_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, v) = http.get_json_status(&format!("{API}/playback/{id}/?did={}", did()), &HDR).await?;
    let Some(r) = v["result"].as_object().map(|_| &v["result"]) else {
        let msg = jstr(&v, &["messages", "__default"]).or_else(|| jstr(&v, &["title"])).unwrap_or_else(|| "empty answer from the playback API".into());
        if jstr(&v, &["messages", "__block", "type"]).as_deref() == Some("region-block") || v["code"].as_str() == Some("600.403") && msg.contains("region") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("OnDemandKorea: {msg}")));
        }
        if msg.to_lowercase().contains("sign in") || msg.to_lowercase().contains("subscri") {
            return Err(ExtractError::login(format!("OnDemandKorea: {msg}")));
        }
        return Err(ExtractError::unavailable(format!("OnDemandKorea: {msg}")));
    };
    let re720 = crate::extract::util::regex_cached(r"_720(p?)\.m3u8").expect("valid regex");
    let mut formats = Vec::new();
    for (i, l) in links(r).into_iter().enumerate() {
        let hi = re720.replace(&l, "_1080${1}.m3u8").into_owned();
        if hi != l && http.get_text(&hi, &[]).await.is_ok() {
            formats.push(Format::hls(&format!("hls-{i}-1080"), &hi));
            continue;
        }
        formats.push(Format::hls(&format!("hls-{i}"), &l));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("OnDemandKorea: no stream for this video"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for t in r["text_tracks"].as_array().into_iter().flatten() {
        let Some(u) = jstr(t, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = jstr(t, &["codec"]).or_else(|| url_ext(&u)).unwrap_or_else(|| "vtt".into());
        subtitles
            .entry(jstr(t, &["language"]).unwrap_or_else(|| "und".into()))
            .or_insert_with(Vec::new)
            .push(Subtitle { url: u, ext, name: jstr(t, &["label"]) });
    }
    let ep = &r["episode"];
    let title = [jstr(ep, &["program", "title"]), jstr(ep, &["title"])].into_iter().flatten().collect::<Vec<_>>().join(": ");
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: if title.is_empty() { id.clone() } else { title },
        extractor: "OnDemandKorea".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(ep, &["images", "thumbnail"]),
        upload_date: jstr(ep, &["release_date"]).map(|d| d.replace('-', "")).filter(|d| d.len() == 8),
        duration: jnum(r, &["duration"]).map(|d| d / 1000.0),
        formats,
        subtitles,
        ..Default::default()
    }))
}

async fn program(http: &Http, url: &str, pid: &str) -> Result<Extracted> {
    let mut entries = Vec::new();
    for page in 1..=200 {
        let (_, v) = http.get_json_status(&format!("{API}/program/{pid}/episodes/?page={page}&page_size=100"), &HDR).await?;
        let items = v["result"]["results"].as_array().cloned().unwrap_or_default();
        for e in &items {
            let Some(id) = e["id"].as_i64().map(|n| n.to_string()).or_else(|| jstr(e, &["id"])) else { continue };
            entries.push(Entry {
                url: format!("https://www.ondemandkorea.com/player/vod/{pid}?contentId={id}"),
                id: Some(id),
                title: jstr(e, &["title"]),
                ..Default::default()
            });
        }
        if items.len() < 100 || v["result"]["next"].is_null() {
            break;
        }
    }
    if entries.is_empty() {
        return Err(ExtractError::unavailable("OnDemandKorea: this program has no episodes"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid.to_string(),
        title: pid.to_string(),
        extractor: "OnDemandKoreaProgram".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(content_id("https://www.ondemandkorea.com/player/vod/ask-us-anything?contentId=686471").as_deref(), Some("686471"));
        assert_eq!(
            content_id("https://www.ondemandkorea.com/en/player/vod/capture-the-moment-how-is-that-possible?contentId=1605006").as_deref(),
            Some("1605006")
        );
        assert_eq!(program_id("https://www.ondemandkorea.com/player/vod/uskn-news").as_deref(), Some("uskn-news"));
        assert_eq!(program_id("https://www.ondemandkorea.com/en/player/vod/the-land").as_deref(), Some("the-land"));
        assert_eq!(program_id("https://www.ondemandkorea.com/player/vod/the-outlaws?contentId=369531"), None);
        assert_eq!(did().len(), 36);
        let r = serde_json::json!({"sources": [{"url": "https://a/x_720p.m3u8"}], "manifest": [{"url": "https://a/x_720p.m3u8"}, {"url": "https://b/y.m3u8"}]});
        assert_eq!(links(&r), vec!["https://a/x_720p.m3u8".to_string(), "https://b/y.m3u8".to_string()]);
    }
}
