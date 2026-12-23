//! 9News (`9news.com.au/<section>/<slug>/<id>` articles and `9news.com.au/videos/...` clips), as yt-dlp's 9News: the
//! page's state names the Brightcove video and account, handed to dx's Brightcove player. The site now keeps that in
//! `window.__staticRouterHydrationData` (`loaderData.*.{video,asset}.extensions.brightcoveId`, `brightcove.account`, or
//! an article's video block); the older `__INITIAL_STATE__` (`videoIndex`) is still read.

use super::common::{rx, search};
use crate::extract::util::{json_after_re, jstr};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;

/// The account an article's video block calls `network` (Nine's main Brightcove account, as the clip pages name it).
const NETWORK_ACCOUNT: &str = "664969388001";

fn id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?9news\.com\.au/(?:[\w-]+/){2,3}([\w-]+)/?(?:$|[?#])").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

/// (video id, account, player) from the older `__INITIAL_STATE__`.
fn from_initial_state(st: &Value) -> Option<(String, String, Option<String>)> {
    let vid = jstr(st, &["videoIndex", "currentVideo", "brightcoveId"]).or_else(|| {
        st.get("article")?.as_object()?.values().find_map(|a| {
            a.get("media")?.as_array()?.iter().find(|m| jstr(m, &["type"]).as_deref() == Some("video")).and_then(|m| jstr(m, &["urn"]))
        })
    })?;
    let account = jstr(st, &["videoIndex", "config", "account"]).or_else(|| jstr(st, &["videoIndex", "config", "video", "account"]))?;
    Some((vid, account, None))
}

/// (video id, account, player) from the router's hydration data.
fn from_hydration(d: &Value) -> Option<(String, Option<String>, Option<String>)> {
    let loaders = d.get("loaderData")?.as_object()?;
    let mut account = None;
    let mut player = None;
    let mut vid = None;
    for l in loaders.values() {
        if account.is_none() {
            account = jstr(l, &["brightcove", "account"]);
            player = jstr(l, &["brightcove", "player"]);
        }
        if vid.is_none() {
            vid = jstr(l, &["video", "extensions", "brightcoveId"])
                .or_else(|| jstr(l, &["asset", "extensions", "brightcoveId"]))
                .map(|v| (v, None));
        }
        if vid.is_none() {
            let blocks = l.pointer("/asset/body/blocks").and_then(|b| b.as_array());
            vid = blocks.into_iter().flatten().filter_map(|b| b.get("videos")?.as_array()).flatten().find_map(|v| {
                let p = v.get("provider")?;
                if jstr(p, &["type"]).as_deref() != Some("brightcove") {
                    return None;
                }
                Some((jstr(p, &["id"])?, jstr(p, &["account"])))
            });
        }
    }
    let (vid, block_account) = vid?;
    let account = account.or(block_account.map(|a| if a == "network" { NETWORK_ACCOUNT.to_string() } else { a }));
    Some((vid, account, player))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let mut found = json_after_re(&page, &rx(r"var\s+__INITIAL_STATE__\s*="))
        .as_ref()
        .and_then(from_initial_state)
        .map(|(v, a, p)| (v, Some(a), p));
    if found.is_none() {
        let raw = search(&page, &[r#"window\.__staticRouterHydrationData\s*=\s*JSON\.parse\(("(?:[^"\\]|\\.)*")\)"#]);
        let data: Option<Value> = raw
            .and_then(|r| serde_json::from_str::<String>(&r).ok())
            .and_then(|s| serde_json::from_str(&s).ok());
        found = data.as_ref().and_then(from_hydration);
    }
    let (vid, account, player) = found.ok_or_else(|| ExtractError::unavailable("9News: no video on this page"))?;
    let account = account.filter(|a| a.bytes().all(|b| b.is_ascii_digit())).unwrap_or_else(|| NETWORK_ACCOUNT.to_string());
    let player = player.unwrap_or_else(|| "default".into());
    Ok(Extracted::Url { url: format!("https://players.brightcove.net/{account}/{player}_default/index.html?videoId={vid}") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert!(matches("https://www.9news.com.au/videos/national/fair-trading-pulls-dozens-of-toys-from-shelves/clqgc7dvj000y0jnvfism0w5m"));
        assert!(matches("https://www.9news.com.au/national/outrage-as-parents-banned-from-giving-gifts-to-kindergarten-teachers/e19b49d4-a1a4-4533-9089-6e10e2d9386a"));
        assert!(!matches("https://www.9news.com.au/national"));
    }

    #[test]
    fn hydration() {
        let clip = json!({"loaderData": {"0-1": {"brightcove": {"account": "664969388001", "player": "afBXxMElf"},
            "video": {"extensions": {"brightcoveId": "6343717246112"}}}}});
        assert_eq!(from_hydration(&clip), Some(("6343717246112".into(), Some("664969388001".into()), Some("afBXxMElf".into()))));
        let article = json!({"loaderData": {"0-1": {"asset": {"body": {"blocks": [{"type": "VIDEOS",
            "videos": [{"type": "VIDEO", "provider": {"id": "6343716797112", "type": "brightcove", "account": "network"}}]}]}}}}});
        assert_eq!(from_hydration(&article), Some(("6343716797112".into(), Some(NETWORK_ACCOUNT.into()), None)));
    }
}
