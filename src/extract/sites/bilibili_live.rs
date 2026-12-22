//! Bilibili live rooms (`live.bilibili.com/<room>`, `/blanc/<room>`, `/h5/<room>`): the room's play-info API lists
//! FLV and HLS (MPEG-TS and fMP4) streams on a few hosts each. dx records the FLV one (until stopped or `--timeout`).
//! Without a signed-in session (`--cookies`) Bilibili serves up to 720p.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const REFERER: &str = "https://live.bilibili.com/";

fn room_id(url: &str) -> Option<String> {
    if host(url) != "live.bilibili.com" {
        return None;
    }
    let p = path_parts(url);
    let id = match p.as_slice() {
        [id] => id,
        [pre, id] if pre == "blanc" || pre == "h5" => id,
        _ => return None,
    };
    (!id.is_empty() && id.len() <= 12 && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    room_id(url).is_some()
}

async fn api(http: &Http, path: &str) -> Result<Value> {
    let d = http.get_json(&format!("https://api.live.bilibili.com/{path}"), &[("Referer", REFERER)]).await?;
    if d["code"].as_i64() != Some(0) {
        let msg = jstr(&d, &["message"]).or_else(|| jstr(&d, &["msg"])).unwrap_or_default();
        return Err(ExtractError::unavailable(format!("Bilibili live: {msg} (code {})", d["code"])));
    }
    Ok(d["data"].clone())
}

/// The quality name Bilibili gives a `qn` number, and the height its description names (`1080P 蓝光`).
fn quality_note(qn: u64, descs: &Value) -> (Option<String>, Option<u32>) {
    let Some(d) = descs.as_array().and_then(|a| a.iter().find(|d| d["qn"].as_u64() == Some(qn))) else { return (None, None) };
    let height = jstr(d, &["media_base_desc", "detail_desc", "desc"])
        .or_else(|| jstr(d, &["media_base_desc", "brief_desc", "desc"]))
        .and_then(|t| t.split(['P', 'p']).next().and_then(|n| n.trim().parse().ok()));
    (jstr(d, &["desc"]), height)
}

/// Every stream the play info lists, HLS first.
fn formats_of(play: &Value) -> Vec<Format> {
    let playurl = &play["playurl_info"]["playurl"];
    let descs = &playurl["g_qn_desc"];
    let mut out = Vec::new();
    for s in playurl["stream"].as_array().into_iter().flatten() {
        let proto = s["protocol_name"].as_str().unwrap_or("");
        for f in s["format"].as_array().into_iter().flatten() {
            let fmt = f["format_name"].as_str().unwrap_or("");
            for c in f["codec"].as_array().into_iter().flatten() {
                let (Some(base), Some(codec)) = (jstr(c, &["base_url"]), jstr(c, &["codec_name"])) else { continue };
                let qn = c["current_qn"].as_u64().unwrap_or(0);
                for (i, u) in c["url_info"].as_array().into_iter().flatten().enumerate() {
                    let (Some(h), Some(extra)) = (jstr(u, &["host"]), jstr(u, &["extra"])) else { continue };
                    let link = format!("{h}{base}{extra}");
                    let id = format!("{}-{codec}-{qn}-{i}", if proto == "http_hls" { fmt } else { "flv" });
                    let mut fm = if proto == "http_hls" { Format::hls(&id, &link) } else { Format::http(&id, &link, "flv") };
                    fm.vcodec = Some(if codec == "hevc" { "hevc".into() } else { "avc1".into() });
                    (fm.format_note, fm.height) = quality_note(qn, descs);
                    if proto == "http_hls" {
                        // A live media playlist, not a master: nothing more to read from it before recording.
                        fm.variant_id = Some(crate::http_dl::stream::plan::SINGLE_VARIANT_ID.to_string());
                    }
                    // dx records a live stream from the FLV file (its stream downloader refuses HLS playlists that have
                    // no end); HEVC plays in fewer players; the first host is the one Bilibili ranks first.
                    fm.preference = Some(match (proto, fmt) {
                        ("http_hls", "ts") => -20,
                        ("http_hls", _) => -21,
                        _ => 0,
                    } - if codec == "hevc" { 2 } else { 0 } - i as i32 * 5);
                    out.push(fm.header("Referer", REFERER));
                }
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let room = room_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let info = api(http, &format!("room/v1/Room/get_info?id={room}")).await?;
    let real = jstr(&info, &["room_id"]).unwrap_or(room.clone());
    if info["live_status"].as_i64() != Some(1) {
        let what = if info["live_status"].as_i64() == Some(2) { "is showing replays (not live)" } else { "is not live now" };
        return Err(ExtractError::new("NOT_LIVE", format!("Bilibili live: room {room} {what}")));
    }
    let play = api(
        http,
        &format!("xlive/web-room/v2/index/getRoomPlayInfo?room_id={real}&qn=10000&codec=0,1&format=0,1,2&mask=0&no_playurl=0&platform=web&protocol=0,1"),
    )
    .await?;
    if play["encrypted"].as_bool() == Some(true) && play["pwd_verified"].as_bool() != Some(true) {
        return Err(ExtractError::login("Bilibili live: this room is locked with a password"));
    }
    let mut formats = formats_of(&play);
    // Some of the listed hosts don't serve the stream (404, or no answer): those go last.
    for f in formats.iter_mut().filter(|f| f.protocol == crate::extract::Protocol::Https) {
        let check = tokio::time::timeout(std::time::Duration::from_secs(8), http.peek(&f.url, &[("Referer", REFERER)]));
        if !matches!(check.await, Ok(Ok(_))) {
            f.preference = Some(-60);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Bilibili live: the room lists no stream (it may be limited to some regions)"));
    }
    let ts = jnum(&play, &["live_time"]).map(|t| t as i64).filter(|t| *t > 0);
    Ok(Extracted::Video(Media {
        id: real.clone(),
        title: jstr(&info, &["title"]).unwrap_or_else(|| format!("room {real}")),
        extractor: "bilibili:live".into(),
        webpage_url: format!("https://live.bilibili.com/{room}"),
        uploader_id: jstr(&info, &["uid"]),
        channel_id: Some(real),
        description: jstr(&info, &["description"]).filter(|d| !d.trim().is_empty()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: info["online"].as_u64(),
        thumbnail: jstr(&info, &["user_cover"]).or_else(|| jstr(&info, &["keyframe"])),
        tags: jstr(&info, &["tags"]).map(|t| t.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()).unwrap_or_default(),
        is_live: Some(true),
        formats,
        http_headers: [("Referer".to_string(), REFERER.to_string())].into_iter().collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rooms() {
        assert_eq!(room_id("https://live.bilibili.com/196"), Some("196".into()));
        assert_eq!(room_id("https://live.bilibili.com/196?broadcast_type=0&is_room_feed=1"), Some("196".into()));
        assert_eq!(room_id("https://live.bilibili.com/blanc/196"), Some("196".into()));
        assert_eq!(room_id("https://live.bilibili.com/p/eden/area-tags"), None);
        assert_eq!(room_id("https://www.bilibili.com/196"), None);
    }

    #[test]
    fn play_info_streams() {
        let play = json!({"playurl_info": {"playurl": {
            "g_qn_desc": [{"qn": 250, "desc": "超清", "media_base_desc": {"detail_desc": {"desc": "720P 超清"}}}],
            "stream": [
                {"protocol_name": "http_stream", "format": [{"format_name": "flv", "codec": [{"codec_name": "avc", "current_qn": 250, "base_url": "/live/a.flv?", "url_info": [{"host": "https://h1", "extra": "x=1"}]}]}]},
                {"protocol_name": "http_hls", "format": [{"format_name": "ts", "codec": [{"codec_name": "avc", "current_qn": 250, "base_url": "/live/a.m3u8?", "url_info": [{"host": "https://h2", "extra": "x=2"}, {"host": "https://h3", "extra": "x=3"}]}]}]}
            ]}}});
        let f = formats_of(&play);
        assert_eq!(f.len(), 3);
        assert_eq!(f[1].url, "https://h2/live/a.m3u8?x=2");
        assert_eq!(f[1].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(f[1].format_note.as_deref(), Some("超清"));
        assert_eq!(f[1].height, Some(720));
        assert!(f[0].preference > f[1].preference && f[1].preference > f[2].preference);
    }
}
