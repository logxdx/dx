//! Craftsy classes (`www.craftsy.com/class/<slug>`): the class's lessons as a playlist of Brightcove videos (handed to
//! dx's Brightcove extractor), read from the class player's Livewire snapshot (`wire:snapshot`, its `lessons` and
//! `accountId`) and its `<video-js>` preview. Lessons whose video ids the page doesn't carry (Craftsy now loads them
//! through a proxied player for members) answer LOGIN_REQUIRED.

use super::common::{attributes, re};
use crate::extract::util::{html_unescape, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://www\.craftsy\.com/class/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// Every object with a `video_id` (or `brightcove_video_id`) inside the lessons tree.
fn lesson_videos(v: &Value, out: &mut Vec<(String, Option<String>)>) {
    match v {
        Value::Object(m) => {
            if let Some(id) = jstr(v, &["video_id"]).or_else(|| jstr(v, &["brightcove_video_id"])) {
                out.push((id, jstr(v, &["title"])));
            } else {
                m.values().for_each(|x| lesson_videos(x, out));
            }
        }
        Value::Array(a) => a.iter().for_each(|x| lesson_videos(x, out)),
        _ => {}
    }
}

/// (lessons, account id, user has access) from the class player.
fn parse(html: &str) -> (Vec<(String, Option<String>)>, Option<String>, bool) {
    static PLAYER: OnceLock<regex::Regex> = OnceLock::new();
    static VJS: OnceLock<regex::Regex> = OnceLock::new();
    let mut lessons = Vec::new();
    let mut account = None;
    let mut access = false;
    for tag in re(&PLAYER, r"<div\b[^>]*\bwire:snapshot=[^>]*>").find_iter(html) {
        let a = attributes(tag.as_str());
        let is_player = a.get("wire:name").map(String::as_str) == Some("class-video-player") || a.get("class").is_some_and(|c| c.contains("class-video-player"));
        if !is_player {
            continue;
        }
        let Some(snap) = a.get("wire:snapshot").and_then(|s| serde_json::from_str::<Value>(s).ok()) else { continue };
        let data = &snap["data"];
        lesson_videos(&data["lessons"], &mut lessons);
        account = jstr(data, &["accountId"]);
        access = data["userHasAccess"].as_bool() == Some(true);
        break;
    }
    if let Some(v) = re(&VJS, r"<video-js\b[^>]*>").find(html) {
        let a = attributes(v.as_str());
        if let Some(id) = a.get("data-video-id").filter(|i| !i.is_empty()) {
            if !lessons.iter().any(|(l, _)| l == id) {
                lessons.push((id.clone(), Some("Preview".into())));
            }
        }
        if account.is_none() {
            account = a.get("data-account").cloned();
        }
    }
    (lessons, account, access)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Craftsy: no such class"),
        _ => e,
    })?;
    let (lessons, account, _access) = parse(&html);
    let account = account.filter(|_| !lessons.is_empty()).ok_or_else(|| {
        ExtractError::login("Craftsy: this class's videos are only for members; pass --cookies from an account with access")
    })?;
    let entries = lessons
        .into_iter()
        .map(|(vid, title)| Entry {
            url: format!("https://players.brightcove.net/{account}/default_default/index.html?videoId={vid}"),
            id: Some(vid),
            title: title.map(|t| html_unescape(&t)),
            ..Default::default()
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        title: meta(&html, &["og:title", "twitter:title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Craftsy".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(slug("https://www.craftsy.com/class/the-midnight-quilt-show-season-5/").as_deref(), Some("the-midnight-quilt-show-season-5"));
        assert!(slug("https://www.craftsy.com/classes").is_none());
        let snap = r#"{"data":{"lessons":[[[{"id":1,"title":"Cupid&#039;s Arrow","video_id":"6316"},{"s":"arr"}]]],"accountId":"6168786647001","userHasAccess":true}}"#;
        let h = format!(
            r#"<div wire:snapshot="{}" wire:name="class-video-player" class="class-video-player"></div><video-js data-account="6168786647001" data-video-id="9999"></video-js>"#,
            snap.replace('&', "&amp;").replace('"', "&quot;")
        );
        let (l, acc, access) = parse(&h);
        assert_eq!(l, vec![("6316".to_string(), Some("Cupid&#039;s Arrow".to_string())), ("9999".to_string(), Some("Preview".to_string()))]);
        assert_eq!(acc.as_deref(), Some("6168786647001"));
        assert!(access);
        assert!(crate::extract::sites::brightcove::matches("https://players.brightcove.net/6168786647001/default_default/index.html?videoId=6316"));
    }
}
