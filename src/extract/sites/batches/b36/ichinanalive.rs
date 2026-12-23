//! 17LIVE (yt-dlp's IchinanaLive, IchinanaLiveClip, IchinanaLiveVOD):
//! - a live room (`17.live/[<lang>/]live/<room>`, `.../profile/r/<room>`): the room's FLV streams while it is on air;
//! - a clip (`17.live/[<lang>/]profile/r/<room>/clip/<id>`): the clip's MP4 files (source, video, transcode);
//! - a VOD (`17.live/ja/vod/<room>/<uuid>`): the VOD's HLS playlist (and its MP4 re-encodes).

use super::common::re;
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

enum Page {
    Live(String),
    Clip(String, String),
    Vod(String),
}

fn page(url: &str) -> Option<Page> {
    static CLIP: OnceLock<regex::Regex> = OnceLock::new();
    static VOD: OnceLock<regex::Regex> = OnceLock::new();
    static LIVE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&CLIP, r"^https?://(?:www\.)?17\.live/(?:[^/]+/)*profile/r/(\d+)/clip/([^/?#]+)").captures(url) {
        return Some(Page::Clip(c[1].to_string(), c[2].to_string()));
    }
    if let Some(c) = re(&VOD, r"^https?://(?:www\.)?17\.live/ja/vod/[^/?#]+/([^/?#]+)").captures(url) {
        return Some(Page::Vod(c[1].to_string()));
    }
    let c = re(&LIVE, r"^https?://(?:www\.)?17\.live/(?:[^/]+/)*(?:live|profile/r)/(\d+)").captures(url)?;
    Some(Page::Live(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn uploader(v: &Value, alt: &str) -> Option<String> {
    jstr(v, &["userInfo", "displayName"]).or_else(|| jstr(v, &["userInfo", alt]))
}

/// The live room's FLV streams, best ("High") first.
fn live_formats(v: &Value, referer: &str) -> Vec<Format> {
    let mut out = Vec::new();
    for (name, value) in v["rtmpUrls"][0].as_object().into_iter().flatten() {
        let Some(u) = value.as_str().filter(|u| u.starts_with("http")) else { continue };
        let mut q = -1;
        if name.contains("web") {
            q -= 1;
        }
        if name.contains("High") {
            q += 4;
        }
        if name.contains("Low") {
            q -= 2;
        }
        let mut f = Format::http(name, u, "flv").header("Referer", referer);
        f.vcodec = Some("h264".into());
        f.acodec = Some("aac".into());
        f.preference = Some(q);
        out.push(f);
    }
    out
}

fn clip_formats(v: &Value, referer: &str) -> Vec<Format> {
    [("videoURL", "video", -1), ("transcodeURL", "transcode", -1), ("srcVideoURL", "srcVideo", 1)]
        .iter()
        .filter_map(|(k, id, q)| {
            let u = jstr(v, &[k]).filter(|u| u.starts_with("http"))?;
            let mut f = Format::http(id, &u, "mp4").header("Referer", referer);
            f.vcodec = Some("h264".into());
            f.acodec = Some("aac".into());
            f.preference = Some(*q);
            Some(f)
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Live(room) => {
            let page = format!("https://17.live/live/{room}");
            let enter = http
                .client()
                .post(format!("https://api-dsa.17app.co/api/v1/lives/{room}/enter"))
                .header("Referer", &page)
                .body(vec![0u8])
                .send()
                .await;
            if let Ok(r) = enter {
                if let Ok(v) = r.json::<Value>().await {
                    if v["message"].as_str() == Some("ended") {
                        return Err(ExtractError::unavailable("17LIVE: this live has ended"));
                    }
                }
            }
            let v = http.get_json(&format!("https://api-dsa.17app.co/api/v1/lives/{room}"), &[("Referer", &page)]).await?;
            let formats = live_formats(&v, &page);
            if formats.is_empty() {
                return Err(ExtractError::unavailable("17LIVE: this room is not live"));
            }
            let up = uploader(&v, "openID");
            let ts = jnum(&v, &["beginTime"]).map(|t| t as i64);
            Ok(Extracted::Video(Media {
                title: up.clone().unwrap_or_else(|| room.clone()),
                uploader: up,
                uploader_id: Some(room.clone()),
                id: room,
                extractor: "17live".into(),
                webpage_url: page,
                like_count: jnum(&v, &["receivedLikeCount"]).map(|n| n as u64),
                view_count: jnum(&v, &["viewerCount"]).map(|n| n as u64),
                thumbnail: jstr(&v, &["coverPhoto"]),
                description: jstr(&v, &["caption"]),
                timestamp: ts,
                is_live: Some(true),
                formats,
                ..Default::default()
            }))
        }
        Page::Clip(room, id) => {
            let page = format!("https://17.live/profile/r/{room}/clip/{id}");
            let v = http.get_json(&format!("https://api-dsa.17app.co/api/v1/clips/{id}"), &[("Referer", &page)]).await?;
            let formats = clip_formats(&v, &page);
            if formats.is_empty() {
                return Err(ExtractError::unavailable("17LIVE: this clip has no video"));
            }
            let up = uploader(&v, "name");
            // `createdAt` is a Unix time (yt-dlp reads it as a date string and gets nothing).
            let ts = jnum(&v, &["createdAt"]).map(|t| t as i64);
            Ok(Extracted::Video(Media {
                title: up.clone().unwrap_or_else(|| id.clone()),
                uploader: up,
                uploader_id: Some(room),
                id,
                extractor: "17live:clip".into(),
                webpage_url: page,
                like_count: jnum(&v, &["likeCount"]).map(|n| n as u64),
                view_count: jnum(&v, &["viewCount"]).map(|n| n as u64),
                thumbnail: jstr(&v, &["imageURL"]),
                duration: jnum(&v, &["duration"]),
                description: jstr(&v, &["caption"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                formats,
                ..Default::default()
            }))
        }
        Page::Vod(id) => {
            let v = http.get_json(&format!("https://wap-api.17app.co/api/v1/vods/{id}"), &[]).await?;
            let mut formats = Vec::new();
            if let Some(u) = jstr(&v, &["vodURL"]).filter(|u| u.starts_with("http")) {
                formats.push(Format::hls("hls", &u));
            }
            for (k, h) in [("videoReencode640", 360), ("videoReencode1280", 720)] {
                if let Some(u) = jstr(&v, &[k]).filter(|u| u.starts_with("http")) {
                    let mut f = Format::http(&format!("http-{h}p"), &u, "mp4");
                    f.height = Some(h);
                    f.preference = Some(-5);
                    formats.push(f);
                }
            }
            if formats.is_empty() {
                return Err(ExtractError::unavailable("17LIVE: this VOD has no video"));
            }
            let ts = jnum(&v, &["createdAt"]).map(|t| t as i64);
            Ok(Extracted::Video(Media {
                title: jstr(&v, &["title"]).unwrap_or_else(|| id.clone()),
                id: jstr(&v, &["vodID"]).unwrap_or(id),
                extractor: "17live:vod".into(),
                webpage_url: url.to_string(),
                uploader: jstr(&v, &["userInfo", "displayName"]),
                uploader_id: jnum(&v, &["userInfo", "roomID"]).map(|r| (r as u64).to_string()),
                channel: jstr(&v, &["userInfo", "name"]),
                channel_id: jstr(&v, &["userInfo", "userID"]),
                like_count: jnum(&v, &["likeCount"]).map(|n| n as u64),
                view_count: jnum(&v, &["viewCount"]).map(|n| n as u64),
                thumbnail: jstr(&v, &["imageURL"]),
                duration: jnum(&v, &["duration"]),
                description: jstr(&v, &["description"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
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
    fn urls_and_formats() {
        assert!(matches!(page("https://17.live/live/3773096"), Some(Page::Live(r)) if r == "3773096"));
        assert!(matches!(page("https://17.live/ja/live/3773096"), Some(Page::Live(r)) if r == "3773096"));
        assert!(matches!(page("https://17.live/ja/profile/r/1789280/clip/1bHQSK8KUieruFXaCH4A4upCzlN"), Some(Page::Clip(r, c)) if r == "1789280" && c == "1bHQSK8KUieruFXaCH4A4upCzlN"));
        assert!(matches!(page("https://17.live/ja/vod/27323042/2cf84520-e65e-4b22-891e-1d3a00b0f068"), Some(Page::Vod(v)) if v == "2cf84520-e65e-4b22-891e-1d3a00b0f068"));
        assert!(page("https://17.live/ja/").is_none());
        let v = serde_json::json!({"rtmpUrls":[{"provider":5,"url":"https://a/x.flv","webUrlHigh":"https://a/h.flv","urlLowQuality":"https://a/l.flv"}]});
        let f = live_formats(&v, "https://17.live/live/1");
        assert_eq!(f.len(), 3);
        assert_eq!(f.iter().find(|f| f.format_id == "webUrlHigh").unwrap().preference, Some(2));
        let c = clip_formats(&serde_json::json!({"videoURL":"https://a/v.mp4","srcVideoURL":"https://a/s.mp4"}), "r");
        assert_eq!((c.len(), c[1].preference), (2, Some(1)));
    }
}
