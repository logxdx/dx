//! Douyu (斗鱼): live rooms (`douyu.com/<room>`, `douyu.com/topic/<x>?rid=<room>`, `douyutv.com/<room>`) and video
//! shows (`v.douyu.com/show/<id>`), as yt-dlp's DouyuTV and DouyuShow.
//!
//! What plain HTTP gives is ported: the room's state (`/betard/<room>`: offline, or replaying VODs in a loop) and a
//! show's details (`window.$DATA`). The stream links themselves (`lapi/live/getH5Play`, `api/stream/getStreamUrl`)
//! must be signed by `ub98484234`, an obfuscated JavaScript function the page ships and yt-dlp runs in PhantomJS
//! next to CryptoJS. dx has no JavaScript engine, so a live room or a show answers EXTRACTOR_FAILED saying so.

use super::common::{rx, search};
use crate::extract::util::{html_unescape, jstr, json_after_re};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Room(String),
    Show(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://v(?:mobile)?\.douyu\.com/show/([0-9a-zA-Z]+)").captures(url) {
        return Some(Kind::Show(c[1].to_string()));
    }
    rx(r"^https?://(?:www\.)?douyu(?:tv)?\.com/(?:topic/\w+\?rid=|[^/?#]+/)*([A-Za-z0-9]+)")
        .captures(url)
        .map(|c| Kind::Room(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn no_js(what: &str) -> ExtractError {
    ExtractError::new(
        "EXTRACTOR_FAILED",
        format!("Douyu: {what}; its stream links must be signed by the page's obfuscated JavaScript (ub98484234), which dx cannot run (no JavaScript engine)"),
    )
}

async fn room(http: &Http, key: &str, url: &str) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    let room_id = search(&page, &[r"\$ROOM\.room_id\s*=\s*(\d+)", r"\broom_id\s*=\s*(\d+)", r#"\\?"room_id\\?"\s*:\s*(\d+)"#])
        .or_else(|| search(&final_url, &[r"douyu(?:tv)?\.com/(\d+)"]))
        .or_else(|| key.bytes().all(|b| b.is_ascii_digit()).then(|| key.to_string()))
        .ok_or_else(|| ExtractError::unavailable("Douyu: no such room"))?;
    if search(&page, &[r#""videoLoop"\s*:\s*(\d+)"#]).as_deref() == Some("1") {
        return Err(ExtractError::unavailable("Douyu: the channel is auto-playing VODs, not live"));
    }
    let info = http.get_json(&format!("https://www.douyu.com/betard/{room_id}"), &[("Referer", &final_url)]).await.unwrap_or(Value::Null);
    let r = info.get("room").cloned().unwrap_or(Value::Null);
    let status = r.get("show_status").map(|s| s.to_string().trim_matches('"').to_string());
    if status.as_deref() == Some("2") || search(&page, &[r"\$ROOM\.show_status\s*=\s*(\d+)"]).as_deref() == Some("2") {
        return Err(ExtractError::unavailable(format!("Douyu: room {room_id} is not live now")));
    }
    if r.get("videoLoop").and_then(|v| v.as_i64()) == Some(1) {
        return Err(ExtractError::unavailable("Douyu: the channel is auto-playing VODs, not live"));
    }
    let name = jstr(&r, &["room_name"]).map(|n| html_unescape(&n)).unwrap_or_else(|| room_id.clone());
    Err(no_js(&format!("room {room_id} ({name}) is live")))
}

async fn show(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let url = url.replace("vmobile.", "v.");
    let (_, page) = http.get_text(&url, &[]).await?;
    let data = json_after_re(&page, &rx(r"window\.\$DATA\s*=")).unwrap_or(Value::Null);
    let title = jstr(&data, &["DATA", "content", "title"]).or_else(|| crate::extract::util::html_title(&page));
    if !page.contains("ub98484234") {
        return Err(ExtractError::unavailable(format!("Douyu: video {id} is gone")));
    }
    Err(no_js(&format!("video {id}{}", title.map(|t| format!(" ({t})")).unwrap_or_default())))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Room(k) => room(http, &k, url).await,
        Kind::Show(id) => show(http, &id, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.douyu.com/pigff"), Some(Kind::Room("pigff".into())));
        assert_eq!(kind("http://www.douyutv.com/85982"), Some(Kind::Room("85982".into())));
        assert_eq!(kind("https://www.douyu.com/topic/ydxc?rid=6560603"), Some(Kind::Room("6560603".into())));
        assert_eq!(kind("http://www.douyu.com/t/lpl"), Some(Kind::Room("lpl".into())));
        assert_eq!(kind("https://v.douyu.com/show/mPyq7oVNe5Yv1gLY"), Some(Kind::Show("mPyq7oVNe5Yv1gLY".into())));
        assert_eq!(kind("https://vmobile.douyu.com/show/rjNBdvnVXNzvE2yw"), Some(Kind::Show("rjNBdvnVXNzvE2yw".into())));
    }
}
