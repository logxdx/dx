//! SHOWROOM, as yt-dlp's showroom extractors:
//! - ShowRoomLive: a room (`showroom-live.com/r/<room_url_key>`): the room status says whether it is live, the
//!   profile gives its name, `live/streaming_url` the `hls_all` master.
//! - ShowRoomVod: an episode (`showroom-live.com/episode/watch?id=<id>`): the page's `episode-data` attribute holds
//!   the details, `episode/streaming_url` the HLS master.

use super::common::{clean_html, rx, search};
use crate::extract::util::{date_from_unix, html_unescape, jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://www.showroom-live.com/api";

enum Kind {
    Live(String),
    Vod(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://(?:www\.)?showroom-live\.com/r/([\w-]+)").captures(url) {
        return Some(Kind::Live(c[1].to_string()));
    }
    rx(r"^https?://(?:www\.)?showroom-live\.com/episode/watch\?(?:[^#]+&)?id=(\w+)").captures(url).map(|c| Kind::Vod(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn text(v: &Value, k: &str) -> Option<String> {
    jstr(v, &[k]).map(|s| clean_html(&s)).filter(|s| !s.is_empty())
}

async fn live(http: &Http, key: &str, url: &str) -> Result<Extracted> {
    let status = http.get_json(&format!("{API}/room/status?room_url_key={key}"), &[]).await?;
    let started = status.get("started_at").and_then(|v| v.as_i64());
    if status.get("is_live").and_then(|v| v.as_bool()) != Some(true) {
        return Err(match started {
            Some(t) if t > 0 => ExtractError::unavailable(format!("SHOWROOM: {key} is not live; the next show starts at {} (unix {t})", date_from_unix(t))),
            _ => ExtractError::unavailable(format!("SHOWROOM: {key} is not live now")),
        });
    }
    let room_id = jstr(&status, &["room_id"])
        .or_else(|| ju64(&status, &["room_id"]).map(|n| n.to_string()))
        .ok_or_else(|| ExtractError::parse("SHOWROOM: no room id"))?;
    let profile = http.get_json(&format!("{API}/room/profile?room_id={room_id}"), &[]).await.unwrap_or(Value::Null);
    let urls = http.get_json(&format!("{API}/live/streaming_url?room_id={room_id}"), &[]).await?;
    let m3u8 = urls
        .get("streaming_url_list")
        .and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .find(|s| jstr(s, &["type"]).as_deref() == Some("hls_all"))
        .and_then(|s| jstr(s, &["url"]))
        .ok_or_else(|| ExtractError::parse("SHOWROOM: no HLS stream for this room"))?;
    let name = text(&profile, "room_name").or_else(|| text(&profile, "main_name")).or_else(|| text(&status, "room_name"));
    let id = profile.get("live_id").and_then(|v| v.as_u64().map(|n| n.to_string()).or_else(|| v.as_str().map(str::to_string)));
    Ok(Extracted::Video(Media {
        id: id.unwrap_or_else(|| room_id.clone()),
        title: name.clone().unwrap_or_else(|| key.to_string()),
        extractor: "showroom:live".into(),
        webpage_url: url.to_string(),
        channel: name,
        channel_id: Some(key.to_string()),
        description: text(&profile, "description"),
        thumbnail: jstr(&profile, &["image_square"]).or_else(|| jstr(&profile, &["image"])),
        view_count: ju64(&profile, &["view_num"]),
        timestamp: started,
        is_live: Some(true),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

async fn vod(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let ep: Value = search(&page, &[r#"id="episode-data"[^>]*?data-episode="([^"]*)""#, r#"data-episode="([^"]*)"[^>]*id="episode-data""#])
        .and_then(|s| serde_json::from_str(&html_unescape(&s)).ok())
        .unwrap_or(Value::Null);
    // The answer also sets the CloudFront cookies the HLS files are signed with.
    let (_, body, cookies) = http.get_with_cookies(&format!("{API}/episode/streaming_url?episode_id={id}"), &[]).await?;
    let urls: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("SHOWROOM: streaming_url is not JSON ({e})")))?;
    let m3u8 = jstr(&urls, &["streaming_url_list", "hls_all", "hls_all"])
        .ok_or_else(|| ExtractError::unavailable("SHOWROOM: this episode has no stream (it may need a ticket; try --cookies)"))?;
    let cf: Vec<String> = cookies.into_iter().filter(|c| c.starts_with("CloudFront-")).collect();
    let mut format = Format::hls("hls", &m3u8);
    if !cf.is_empty() {
        format = format.header("Cookie", &cf.join("; "));
    }
    let ts = ep.get("display_started_at").and_then(|v| v.as_i64());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: text(&ep, "title").unwrap_or_else(|| id.to_string()),
        extractor: "showroom:vod".into(),
        webpage_url: url.to_string(),
        description: text(&ep, "description"),
        duration: ep.get("video_time").and_then(|v| v.as_f64()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        playlist: ep.get("series").and_then(|s| text(s, "name")),
        thumbnail: jstr(&urls, &["thumbnail_url"]),
        formats: vec![format],
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Live(k) => live(http, &k, url).await,
        Kind::Vod(id) => vod(http, &id, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches!(kind("https://www.showroom-live.com/r/48_Yui_Oguri"), Some(Kind::Live(k)) if k == "48_Yui_Oguri"));
        assert!(matches!(kind("https://www.showroom-live.com/episode/watch?id=214"), Some(Kind::Vod(k)) if k == "214"));
        assert!(!matches("https://www.showroom-live.com/"));
    }
}
