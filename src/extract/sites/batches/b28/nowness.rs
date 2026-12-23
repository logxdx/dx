//! NOWNESS (`nowness.com/story/<slug>`, `/films/<slug>`, `/series/<series>/<slug>`, `/category/<c>/<slug>`, also on
//! cn.nowness.com): the site's API names a post's video, played by dx's Brightcove (the account's player named in
//! the site's player iframe), Vimeo or YouTube extractors. Series (`/series/<slug>`) and playlists
//! (`/playlist/<id>`) list their posts.

use super::common::{brightcove_link, re};
use crate::extract::util::{host, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const ACCOUNT: &str = "2385340575001";

#[derive(Debug, PartialEq)]
enum Kind {
    Post(String),
    Series(String),
    Playlist(String),
}

fn kind(url: &str) -> Option<Kind> {
    static POST: OnceLock<regex::Regex> = OnceLock::new();
    static SERIES: OnceLock<regex::Regex> = OnceLock::new();
    static PLAYLIST: OnceLock<regex::Regex> = OnceLock::new();
    let base = r"^https?://(?:(?:www|cn)\.)?nowness\.com/";
    if let Some(c) = re(&POST, &format!(r"{base}(?:story|films|(?:series|category)/[^/?#]+)/([^/?#]+)/?(?:$|[?#])")).captures(url) {
        return Some(Kind::Post(c[1].to_string()));
    }
    if let Some(c) = re(&SERIES, &format!(r"{base}series/([^/?#]+)/?(?:$|[?#])")).captures(url) {
        return Some(Kind::Series(c[1].to_string()));
    }
    re(&PLAYLIST, &format!(r"{base}playlist/(\d+)")).captures(url).map(|c| Kind::Playlist(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn api(http: &Http, url: &str, path: &str) -> Result<Value> {
    let lang = if host(url) == "cn.nowness.com" { "zh-cn" } else { "en-us" };
    http.get_json(&format!("https://api.nowness.com/api/{path}"), &[("X-Nowness-Language", lang)]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("NOWNESS: not found")
        } else {
            e
        }
    })
}

/// The Brightcove player (account, player id) the site's player iframe loads.
fn iframe_player(html: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"players\.brightcove\.net/(\d+)/([\w-]+)_default/").captures(html).map(|c| (c[1].to_string(), c[2].to_string()))
}

/// The link of a post's video, for the extractor of its host.
async fn video_link(http: &Http, post: &Value) -> Result<String> {
    if post["type"] != "video" {
        return Err(ExtractError::unavailable("NOWNESS: this post has no video"));
    }
    let media = post["media"].as_array().into_iter().flatten().find(|m| m["type"] == "video");
    let Some(media) = media else { return Err(ExtractError::unavailable("NOWNESS: this post has no video")) };
    let id = match &media["content"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err(ExtractError::parse("NOWNESS: no video id")),
    };
    match jstr(media, &["source"]).as_deref() {
        Some("brightcove") => {
            let (_, html) = http.get_text(&format!("https://www.nowness.com/iframe?id={id}"), &[]).await.unwrap_or_default();
            let (account, player) = iframe_player(&html).unwrap_or_else(|| (ACCOUNT.into(), "default".into()));
            Ok(brightcove_link(&account, &player, &id))
        }
        Some("vimeo") => Ok(format!("https://vimeo.com/{id}")),
        Some("youtube") => Ok(format!("https://www.youtube.com/watch?v={id}")),
        other => Err(ExtractError::unavailable(format!("NOWNESS: videos hosted on {} aren't supported", other.unwrap_or("?")))),
    }
}

/// A post as a playlist entry (its own page, which this extractor opens).
fn entry(url: &str, post: &Value) -> Option<Entry> {
    let t = &post["translations"][0];
    let slug = jstr(t, &["slug"])?;
    let site = if host(url) == "cn.nowness.com" { "https://cn.nowness.com" } else { "https://www.nowness.com" };
    Some(Entry {
        url: format!("{site}/story/{slug}"),
        id: Some(slug),
        title: jstr(t, &["title"]).map(|s| s.trim().to_string()),
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Post(slug) => {
            let post = api(http, url, &format!("post/getBySlug/{slug}")).await?;
            Ok(Extracted::Url { url: video_link(http, &post).await? })
        }
        Kind::Series(slug) => {
            let s = api(http, url, &format!("series/getBySlug/{slug}")).await?;
            let t = &s["translations"][0];
            Ok(Extracted::Playlist(Playlist {
                id: s["id"].as_u64().map(|i| i.to_string()).unwrap_or(slug.clone()),
                title: jstr(t, &["title"]).or_else(|| jstr(t, &["seoTitle"])).unwrap_or(slug),
                extractor: "nowness:series".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries: s["posts"].as_array().into_iter().flatten().filter_map(|p| entry(url, p)).collect(),
            }))
        }
        Kind::Playlist(id) => {
            let p = api(http, url, &format!("post?PlaylistId={id}")).await?;
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: format!("NOWNESS playlist {id}"),
                extractor: "nowness:playlist".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries: p["items"].as_array().into_iter().flatten().filter_map(|i| entry(url, i)).collect(),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.nowness.com/story/candor-the-art-of-gesticulation"), Some(Kind::Post("candor-the-art-of-gesticulation".into())));
        assert_eq!(kind("https://www.nowness.com/films/candor-the-art-of-gesticulation/"), Some(Kind::Post("candor-the-art-of-gesticulation".into())));
        assert_eq!(kind("https://www.nowness.com/series/nowness-picks/jean-luc-godard-supercut"), Some(Kind::Post("jean-luc-godard-supercut".into())));
        assert_eq!(kind("https://www.nowness.com/series/60-seconds"), Some(Kind::Series("60-seconds".into())));
        assert_eq!(kind("https://www.nowness.com/playlist/3286/i-guess-thats-why-they-call-it-the-blues"), Some(Kind::Playlist("3286".into())));
        assert_eq!(kind("https://www.nowness.com/"), None);
        assert_eq!(iframe_player(r#"src="//players.brightcove.net/2385340575001/zizHCCKkX_default/index.min.js""#), Some(("2385340575001".into(), "zizHCCKkX".into())));
        let e = entry("https://cn.nowness.com/series/x", &json!({"translations":[{"slug":"a-b","title":"A "}]})).unwrap();
        assert_eq!(e.url, "https://cn.nowness.com/story/a-b");
        assert_eq!(e.title.as_deref(), Some("A"));
    }
}
