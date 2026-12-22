//! Dzen (formerly Yandex Zen) channels (`dzen.ru/<name>`, `dzen.ru/id/<channel id>`, also on `zen.yandex.ru`): the
//! channel page's server-side data (`ssrData.exportResponse.feedData`) and the `channel-more` pages after it, as a
//! playlist of the channel's videos and shorts. Single videos are `dzen.rs`'s.

use crate::extract::util::{host, jstr, json_after_re, json_at, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// First path segments that are Dzen's own pages, not channels.
const RESERVED: &[&str] = &[
    "a", "b", "api", "news", "shorts", "watch", "articles", "search", "suite", "help", "legal", "about", "topic", "list",
    "subscriptions", "profile", "editor", "settings", "feed", "sitemap", "interests", "showcase", "games", "pages",
];

fn channel(url: &str) -> Option<String> {
    if !url.starts_with("http") || !matches!(host(url).as_str(), "dzen.ru" | "zen.yandex.ru") {
        return None;
    }
    if crate::extract::sites::dzen::matches(url) {
        return None;
    }
    let p = path_parts(url);
    let name = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["id", id] => id.to_string(),
        [name] if !name.starts_with("media") && !name.starts_with("video") && !RESERVED.contains(name) => name.to_string(),
        _ => return None,
    };
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    ok.then_some(name)
}

pub fn matches(url: &str) -> bool {
    channel(url).is_some()
}

/// The video links of one feed page, and the next page's link.
fn page_entries(feed: &Value, out: &mut Vec<Entry>) -> Option<String> {
    let mut items: Vec<&Value> = feed["items"].as_array().into_iter().flatten().collect();
    let floors: Vec<&Value> = items
        .iter()
        .filter(|i| matches!(jstr(i, &["tab"]).as_deref(), Some("shorts" | "longs")))
        .flat_map(|i| i["items"].as_array().into_iter().flatten())
        .collect();
    items.extend(floors);
    for it in items {
        let Some(link) = jstr(it, &["link"]) else { continue };
        let link = link.split('?').next().unwrap_or(&link).to_string();
        if !crate::extract::sites::dzen::matches(&link) || out.iter().any(|e| e.url == link) {
            continue;
        }
        out.push(Entry { url: link, id: jstr(it, &["id"]), title: jstr(it, &["title"]), ..Default::default() });
    }
    jstr(feed, &["more", "link"]).filter(|l| l.starts_with("http"))
}

fn next_page_id(link: &str) -> Option<String> {
    crate::extract::util::query_param(link, "next_page_id")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let name = channel(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // As for videos: past Yandex's single-sign-on check with the cookie it sets after it.
    let cookie = match http.cookie_header("https://dzen.ru/") {
        Some(c) => format!("{c}; zen_sso_checked=1"),
        None => "zen_sso_checked=1".to_string(),
    };
    let headers = [("Cookie", cookie.as_str())];
    let (mut page_url, mut html) = http.get_text(url, &headers).await?;
    if host(&page_url).ends_with("passport.yandex.ru") {
        static IT: OnceLock<Regex> = OnceLock::new();
        let re = IT.get_or_init(|| Regex::new(r"(?:var|let|const)\s+it\s*=").unwrap());
        let ret = json_after_re(&html, re).and_then(|v| jstr(&v, &["retpath"])).ok_or_else(|| ExtractError::parse("Dzen: sign-on page without a way back"))?;
        (page_url, html) = http.get_text(&ret, &headers).await?;
    }
    if page_url.contains("/showcaptcha") {
        return Err(ExtractError::blocked("dzen.ru"));
    }
    static PARAMS: OnceLock<Regex> = OnceLock::new();
    let re = PARAMS.get_or_init(|| Regex::new(r#"_params\s*=\s*\(\s*\{"ssrData""#).unwrap());
    let start = re.find(&html).ok_or_else(|| ExtractError::unavailable("Dzen: no such channel"))?.start();
    let params = json_at(&html, html[start..].find('{').map(|i| start + i).unwrap_or(start)).ok_or_else(|| ExtractError::parse("Dzen: unreadable channel data"))?;
    let export = &params["ssrData"]["exportResponse"];
    if !export["feedData"].is_object() {
        return Err(ExtractError::unavailable("Dzen: no such channel"));
    }
    let mut entries = Vec::new();
    let mut next = page_entries(&export["feedData"], &mut entries);
    let mut last_page_id = None;
    // At most 200 more pages.
    for _ in 0..200 {
        let Some(link) = next.take() else { break };
        let pid = next_page_id(&link);
        if pid.is_none() || pid == last_page_id {
            break;
        }
        last_page_id = pid;
        let Ok(feed) = http.get_json(&link, &headers).await else { break };
        next = page_entries(&feed, &mut entries);
    }
    let source = &export["channel"]["source"];
    Ok(Extracted::Playlist(Playlist {
        id: name.clone(),
        title: jstr(source, &["title"]).unwrap_or_else(|| name.clone()),
        extractor: "dzen.ru:channel".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        uploader: jstr(source, &["title"]),
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(channel("https://zen.yandex.ru/tok_media").as_deref(), Some("tok_media"));
        assert_eq!(channel("https://dzen.ru/tok_media").as_deref(), Some("tok_media"));
        assert_eq!(channel("https://zen.yandex.ru/id/606fd806cc13cb3c58c05cf5").as_deref(), Some("606fd806cc13cb3c58c05cf5"));
        assert_eq!(channel("https://dzen.ru/id/606fd806cc13cb3c58c05cf5").as_deref(), Some("606fd806cc13cb3c58c05cf5"));
        assert_eq!(channel("https://zen.yandex.ru/jony_me").as_deref(), Some("jony_me"));
        // Dzen's video pages stay with dzen.rs.
        assert_eq!(channel("https://dzen.ru/video/watch/6002240ff8b1af50bb2da5e3"), None);
        assert_eq!(channel("https://dzen.ru/shorts/6002240ff8b1af50bb2da5e3"), None);
        assert_eq!(channel("https://dzen.ru/media/id/606fd806cc13cb3c58c05cf5/vot-eto-60c7c443da18892ebfe85ed7"), None);
        assert_eq!(channel("https://dzen.ru/news"), None);
        assert_eq!(channel("https://dzen.ru/"), None);
    }

    #[test]
    fn feed() {
        let feed = serde_json::json!({"items": [
            {"tab": "longs", "items": [{"id": "a1", "title": "A", "link": "https://dzen.ru/video/watch/63344d3e1709370076f7a145?rid=1"}]},
            {"tab": "articles", "items": [{"link": "https://dzen.ru/a/xyz"}]},
            {"tab": "shorts", "items": [{"id": "b", "link": "https://dzen.ru/shorts/63344d3e1709370076f7a146"}]}],
            "more": {"link": "https://dzen.ru/api/web/v1/channel-more?next_page_id=p2&channel_id=x"}});
        let mut out = Vec::new();
        let next = page_entries(&feed, &mut out);
        assert_eq!(out.iter().map(|e| e.url.as_str()).collect::<Vec<_>>(), vec![
            "https://dzen.ru/video/watch/63344d3e1709370076f7a145",
            "https://dzen.ru/shorts/63344d3e1709370076f7a146"
        ]);
        assert_eq!(next.as_deref().and_then(next_page_id).as_deref(), Some("p2"));
    }
}
