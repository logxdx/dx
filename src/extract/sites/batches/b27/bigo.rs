//! Bigo Live streams (`bigo.tv/<user>`, `bigo.tv/<lang>/<user>`): the site's studio API gives the room's HLS link
//! while the user is live. Claims every `bigo.tv/[<lang>/]<name>` path, as yt-dlp does, except the site's own pages.

use super::common::cap;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

/// Site pages that are not user rooms.
const RESERVED: &[&str] = &["show", "game", "games", "live", "user", "about", "help", "privacy", "terms", "download", "static", "assets", "official_website", "act", "web", "search"];

fn user_id(url: &str) -> Option<String> {
    let id = cap(r"^https?://(?:www\.)?bigo\.tv/(?:[a-z]{2,}(?:-[a-zA-Z]+)?/)?([^/?#]+)/?(?:[?#]|$)", url, "")?;
    (!RESERVED.contains(&id.as_str()) && !id.contains('.')).then_some(id)
}

pub fn matches(url: &str) -> bool {
    user_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let user = user_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = http
        .post_form("https://ta.bigo.tv/official_website/studio/getInternalStudioInfo", &[("siteId", &user)], &[("Accept", "application/json")])
        .await?;
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Bigo: invalid JSON answer"))?;
    if v["code"].as_i64().unwrap_or(0) != 0 {
        return Err(ExtractError::unavailable(format!(
            "Bigo says: {} (code {})",
            jstr(&v, &["msg"]).unwrap_or_default(),
            v["code"]
        )));
    }
    let d = &v["data"];
    let alive = d["alive"].as_i64().map(|a| a != 0).or_else(|| d["alive"].as_bool()).unwrap_or(false);
    if !alive {
        return Err(ExtractError::unavailable(format!("Bigo: {user} is not live right now")));
    }
    let hls = jstr(d, &["hls_src"]).filter(|h| h.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Bigo: the room has no stream link"))?;
    let id = jstr(d, &["roomId"]).filter(|r| r != "0" && !r.is_empty()).unwrap_or_else(|| user.clone());
    let title = jstr(d, &["roomTopic"]).filter(|t| !t.is_empty()).or_else(|| jstr(d, &["nick_name"]).filter(|t| !t.is_empty())).unwrap_or_else(|| user.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "Bigo".into(),
        webpage_url: url.to_string(),
        uploader: jstr(d, &["nick_name"]).filter(|t| !t.is_empty()),
        uploader_id: Some(user),
        thumbnail: jstr(d, &["snapshot"]),
        is_live: Some(true),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::user_id("https://www.bigo.tv/ja/221338632").as_deref(), Some("221338632"));
        assert_eq!(super::user_id("https://www.bigo.tv/th/Tarlerm1304").as_deref(), Some("Tarlerm1304"));
        assert_eq!(super::user_id("https://bigo.tv/115976881").as_deref(), Some("115976881"));
        assert_eq!(super::user_id("https://www.bigo.tv/"), None);
        assert_eq!(super::user_id("https://www.bigo.tv/ja/show/x"), None);
        assert_eq!(super::user_id("https://www.bigo.tv/favicon.ico"), None);
    }
}
