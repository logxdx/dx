//! Sky News Australia (`skynews.com.au/<section>/<sub>/<slug>/video/<hex id>`; the site now redirects to
//! news24.com.au with the same path shape, claimed too): News Corp's content API (`content.api.news/v3/videos/<id>`,
//! with the web player's public key) names the Brightcove video (`<account>-<video id>`), handed to dx's Brightcove
//! extractor with the API's headline as title. The page's `embedcode` is the fallback when the API has no record.

use super::common::search;
use crate::extract::sites::brightcove;
use crate::extract::util::{date_from_iso, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;

/// The key Sky News' web player sends to the content API (public, in every page).
const API_KEY: &str = "6krsj3w249nk779d8fukqx9f";

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.trim_start_matches("www.");
    if !matches!(h, "skynews.com.au" | "news24.com.au") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [_, _, _, v, id, ..] if v == "video" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c.is_ascii_lowercase()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// (account, video id) of an embed code `<account>-<video id>`.
fn split_embed(code: &str) -> Option<(String, String)> {
    let (a, v) = code.split_once('-')?;
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    (num(a) && num(v)).then(|| (a.to_string(), v.to_string()))
}

fn embed_of(content: &Value) -> Option<String> {
    let p = &content["platform"];
    (p["system"].as_str() == Some("brightcove")).then(|| p["id"].as_str().map(str::to_string)).flatten()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let by_id = http.get_json(&format!("https://content.api.news/v3/videos/{id}?api_key={API_KEY}"), &[]).await.ok();
    let mut content = by_id.as_ref().map(|d| d["content"].clone()).unwrap_or(Value::Null);
    let mut code = embed_of(&content);
    if code.is_none() {
        let (_, html) = http.get_text(url, &[]).await?;
        let c = search(&html, &[r#"embedcode\s?=\s?"([^"]+)""#]).ok_or_else(|| ExtractError::unavailable("Sky News: no video on this page"))?;
        if let Ok(d) = http.get_json(&format!("https://content.api.news/v3/videos/brightcove/{c}?api_key={API_KEY}"), &[]).await {
            content = d["content"].clone();
        }
        code = Some(c);
    }
    let code = code.unwrap_or_default();
    let (account, video) = split_embed(&code).ok_or_else(|| ExtractError::parse(format!("Sky News: unexpected embed code {code}")))?;
    let player = format!("https://players.brightcove.net/{account}/default_default/index.html?videoId={video}");
    match brightcove::extract(http, &player).await? {
        Extracted::Video(mut m) => {
            // yt-dlp titles the video with the API's caption, which is a sentence of description; the headline is
            // the title the site shows, and the caption becomes the description.
            if let Some(t) = content["headline"]["default"].as_str().filter(|t| !t.is_empty()) {
                m.title = t.to_string();
                if let Some(c) = content["caption"].as_str().filter(|c| !c.is_empty()) {
                    m.description = Some(c.to_string());
                }
            } else if let Some(t) = content["caption"].as_str().filter(|t| !t.is_empty()) {
                m.title = t.to_string();
            }
            if let Some(d) = content["date"]["created"].as_str().and_then(date_from_iso) {
                m.upload_date = Some(d);
            }
            m.webpage_url = url.to_string();
            Ok(Extracted::Video(m))
        }
        other => Ok(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_codes() {
        let u = "https://www.skynews.com.au/world-news/united-states/incredible-vision-shows-lava-overflowing-from-spains-la-palma-volcano/video/0f4c6243d6903502c01251f228b91a71";
        assert_eq!(video_id(u).as_deref(), Some("0f4c6243d6903502c01251f228b91a71"));
        assert!(matches("https://www.news24.com.au/world/united-states/incredible-vision/video/0f4c6243d6903502c01251f228b91a71"));
        assert!(!matches("https://www.skynews.com.au/world-news/united-states/some-article/news-story/0f4c6243d6903502c01251f228b91a71"));
        assert_eq!(split_embed("5348771529001-6277184925001"), Some(("5348771529001".into(), "6277184925001".into())));
        let c = json!({"platform": {"id": "5348771529001-6277184925001", "system": "brightcove"}});
        assert_eq!(embed_of(&c).as_deref(), Some("5348771529001-6277184925001"));
    }
}
