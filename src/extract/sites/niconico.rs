//! Niconico videos (`nicovideo.jp/watch/<id>`, `nico.ms/<id>`, `embed.nicovideo.jp/watch/<id>`) through the watch
//! API (as a guest, or signed in with `--cookies`) and the HLS access-rights API, whose `domand_bid` cookie the
//! stream needs. Members-only, paid and premium-only videos answer LOGIN_REQUIRED; Japan-only ones GEO_BLOCKED.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

const FRONTEND: [(&str, &str); 2] = [("X-Frontend-ID", "6"), ("X-Frontend-Version", "0")];

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let raw = match h.as_str() {
        "nico.ms" => p.first()?.clone(),
        "nicovideo.jp" | "sp.nicovideo.jp" | "embed.nicovideo.jp" => match p.as_slice() {
            [w, id, ..] if w == "watch" || w == "shorts" => id.clone(),
            _ => return None,
        },
        _ => return None,
    };
    let digits = raw.trim_start_matches(|c: char| c.is_ascii_lowercase());
    let ok = raw.len() - digits.len() <= 2 && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    ok.then_some(raw)
}

fn refusal(reason: &str, msg: String) -> ExtractError {
    match reason {
        "DOMESTIC_VIDEO" | "HIGH_RISK_COUNTRY_VIDEO" => ExtractError::new("GEO_BLOCKED", "Niconico: this video plays only in Japan (try --proxy)"),
        "CHANNEL_MEMBER_ONLY" | "HARMFUL_VIDEO" | "HIDDEN_VIDEO" | "PPV_VIDEO" | "PREMIUM_ONLY" => ExtractError::login(format!("Niconico: {msg} (pass --cookies from a signed-in session)")),
        _ => ExtractError::unavailable(format!("Niconico: {msg}")),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let path = if http.has_cookies_for("https://www.nicovideo.jp/") { "v3" } else { "v3_guest" };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let (_, resp) = http.get_json_status(&format!("https://www.nicovideo.jp/api/watch/{path}/{id}?actionTrackId=AAAAAAAAAA_{now}"), &FRONTEND).await?;
    let d = &resp["data"];
    if jnum(&resp, &["meta", "status"]) != Some(200.0) {
        let reason = jstr(d, &["reasonCode"]).unwrap_or_default();
        let code = jstr(&resp, &["meta", "errorCode"]).unwrap_or_else(|| "error".into());
        return Err(refusal(&reason, format!("{code} {reason}").trim().to_string()));
    }
    let dm = &d["media"]["domand"];
    let avail = |k: &str| -> Vec<String> {
        dm[k].as_array().into_iter().flatten().filter(|v| v["isAvailable"].as_bool() == Some(true)).filter_map(|v| jstr(v, &["id"])).collect()
    };
    let (videos, audios) = (avail("videos"), avail("audios"));
    let key = jstr(dm, &["accessRightKey"]);
    let track = jstr(d, &["client", "watchTrackId"]);
    let (Some(key), Some(track)) = (key, track) else {
        return Err(ExtractError::login("Niconico: no stream for guests (pass --cookies from a signed-in session)"));
    };
    if videos.is_empty() || audios.is_empty() {
        return Err(ExtractError::login("Niconico: no stream for guests (pass --cookies from a signed-in session)"));
    }
    let outputs: Vec<Value> = videos.iter().flat_map(|v| audios.iter().map(move |a| json!([v, a]))).collect();
    let mut h: Vec<(&str, &str)> = FRONTEND.to_vec();
    h.extend([("Accept", "application/json;charset=utf-8"), ("X-Access-Right-Key", key.as_str()), ("X-Request-With", "https://www.nicovideo.jp")]);
    let (rights, cookies) = http
        .post_json_cookies(&format!("https://nvapi.nicovideo.jp/v1/watch/{id}/access-rights/hls?actionTrackId={track}"), &json!({ "outputs": outputs }), &h)
        .await?;
    let m3u8 = jstr(&rights, &["data", "contentUrl"]).ok_or_else(|| ExtractError::unavailable("Niconico gave no stream link"))?;
    let mut f = Format::hls("hls", &m3u8);
    let bid: Vec<&String> = cookies.iter().filter(|c| c.starts_with("domand_bid=")).collect();
    if let Some(c) = bid.first() {
        f = f.header("Cookie", c);
    }
    let v = &d["video"];
    let ts = jstr(v, &["registeredAt"]).and_then(|t| unix_from_iso(&t));
    let owner = if d["channel"].is_object() { &d["channel"] } else { &d["owner"] };
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "niconico".into(),
        webpage_url: format!("https://www.nicovideo.jp/watch/{id}"),
        description: jstr(v, &["description"]),
        uploader: jstr(owner, &["nickname"]).or_else(|| jstr(owner, &["name"])),
        uploader_id: jstr(owner, &["id"]),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(v, &["count", "view"]),
        like_count: ju64(v, &["count", "like"]),
        tags: d["tag"]["items"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["name"])).collect()).unwrap_or_default(),
        thumbnail: jstr(v, &["thumbnail", "ogp"]).or_else(|| jstr(v, &["thumbnail", "largeUrl"])).or_else(|| jstr(v, &["thumbnail", "url"])),
        formats: vec![f],
        http_headers: [("Referer".to_string(), "https://www.nicovideo.jp/".to_string()), ("Origin".to_string(), "https://www.nicovideo.jp".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("https://www.nicovideo.jp/watch/sm9").as_deref(), Some("sm9"));
        assert_eq!(super::video_id("https://www.nicovideo.jp/watch/1173108780").as_deref(), Some("1173108780"));
        assert_eq!(super::video_id("https://nico.ms/so38016254").as_deref(), Some("so38016254"));
        assert_eq!(super::video_id("https://embed.nicovideo.jp/watch/sm9?jsonapi=1").as_deref(), Some("sm9"));
        assert_eq!(super::video_id("https://www.nicovideo.jp/ranking"), None);
        assert_eq!(super::video_id("https://www.nicovideo.jp/watch/lv123abc"), None);
    }
}
