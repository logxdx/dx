//! GoodGame live streams (`goodgame.ru/<channel>`): the API's `users/<channel>/stream` record names the stream key;
//! a live channel plays `hls.goodgame.ru/manifest/<key>_master.m3u8`, an offline one answers VIDEO_UNAVAILABLE.
//! yt-dlp claims every one-segment goodgame.ru path except `channel/`; the site's own sections are left out here.

use crate::extract::util::path_parts;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

/// Site sections that are not channels.
const RESERVED: &[&str] = &[
    "channel", "channels", "api", "news", "streams", "games", "game", "clips", "clip", "tournaments", "login", "register", "user", "users",
    "settings", "faq", "help", "about", "rules", "search", "blog", "shop", "premium", "partners", "files", "static", "css", "js", "img",
    "chat", "player", "video", "videos", "top", "cups", "ratings",
];

fn channel(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str()? != "goodgame.ru" {
        return None;
    }
    let p = path_parts(url);
    let name = p.first()?;
    let ok = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '*' | '-'));
    (ok && p.len() == 1 && !RESERVED.contains(&name.to_ascii_lowercase().as_str())).then(|| name.clone())
}

pub fn matches(url: &str) -> bool {
    channel(url).is_some()
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let name = channel(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://goodgame.ru/api/4/users/{}/stream", crate::extract::util::enc(&name)), &[]).await?;
    let key = text(&d["streamkey"]).ok_or_else(|| ExtractError::unavailable(format!("GoodGame: no channel {name}")))?;
    if d["status"].as_bool() != Some(true) {
        return Err(ExtractError::unavailable(format!("GoodGame: {name} is offline")));
    }
    let thumb = d["preview"].as_str().map(|p| if p.starts_with("//") { format!("https:{p}") } else { p.to_string() });
    Ok(Extracted::Video(Media {
        id: key.clone(),
        title: d["title"].as_str().map(str::to_string).unwrap_or_else(|| name.clone()),
        extractor: "goodgame:stream".into(),
        webpage_url: url.to_string(),
        channel: d["channelkey"].as_str().map(str::to_string),
        channel_id: text(&d["id"]),
        uploader: d["streamer"]["username"].as_str().map(str::to_string),
        uploader_id: text(&d["streamer"]["id"]),
        thumbnail: thumb,
        is_live: Some(true),
        age_limit: d["adult"].as_bool().filter(|a| *a).map(|_| 18),
        formats: vec![Format::hls("hls", &format!("https://hls.goodgame.ru/manifest/{key}_master.m3u8"))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(channel("https://goodgame.ru/TGW#autoplay").as_deref(), Some("TGW"));
        assert_eq!(channel("https://goodgame.ru/Mr.Gray").as_deref(), Some("Mr.Gray"));
        assert_eq!(channel("https://goodgame.ru/HeDoPa3yMeHue*").as_deref(), Some("HeDoPa3yMeHue*"));
        assert!(!matches("https://goodgame.ru/channel/TGW"));
        assert!(!matches("https://goodgame.ru/news"));
        assert!(!matches("https://goodgame.ru/"));
    }
}
