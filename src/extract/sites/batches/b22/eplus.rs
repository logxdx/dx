//! e+ Streaming+ (`live.eplus.jp/ex/player?ib=<key>`, `live.eplus.jp/<n>`, `live.eplus.jp/sample`), as yt-dlp's eplus:
//! the player page's `var app = {...}` describes the event and `var listChannels = [...]` its HLS links, there only
//! for a ticket holder. A page that sends to the member login needs the account's cookies (`--cookies`); dx doesn't
//! log in with a password.

use super::common::rx;
use crate::extract::util::{json_after_re, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn id(url: &str) -> Option<String> {
    if let Some(c) = rx(r"^https?://live\.eplus\.jp/ex/player\?ib=((?:\w|%2B|%2F){86}%3D%3D)").captures(url) {
        return Some(c[1].to_string());
    }
    rx(r"^https?://live\.eplus\.jp/(sample|\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

/// `202107192300` (JST) as seconds since 1970.
fn release_ts(s: &str) -> Option<i64> {
    if s.len() < 12 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let iso = format!("{}-{}-{}T{}:{}:00+09:00", &s[0..4], &s[4..6], &s[6..8], &s[8..10], &s[10..12]);
    crate::extract::util::unix_from_iso(&iso)
}

/// (is live, error) for the event's delivery state.
fn state(app: &Value) -> std::result::Result<bool, ExtractError> {
    let when = jstr(app, &["event_datetime_text"]).unwrap_or_default();
    match jstr(app, &["delivery_status"]).as_deref() {
        Some("PREPARING") => Err(ExtractError::unavailable(format!("e+: this live event will begin at {when} JST"))),
        Some("STARTED") => Ok(true),
        Some("STOPPED") if jstr(app, &["archive_mode"]).as_deref() != Some("ON") => {
            Err(ExtractError::unavailable("e+: this event has ended and there is no archive for this event"))
        }
        Some("STOPPED") | Some("WAIT_CONFIRM_ARCHIVED") => {
            Err(ExtractError::unavailable("e+: this event has ended, and the archive will be available shortly"))
        }
        Some("CONFIRMED_ARCHIVE") => Ok(false),
        _ => Ok(true),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    if final_url.starts_with("https://live.eplus.jp/member/auth") {
        return Err(ExtractError::login("e+: this event needs an e+ account; pass the browser's cookies with --cookies"));
    }
    let app = json_after_re(&page, &rx(r"<script>\s*var app\s*="))
        .ok_or_else(|| ExtractError::parse("e+: no event data in the player page"))?;
    if jstr(&app, &["drm_mode"]).as_deref() == Some("ON") {
        return Err(ExtractError::drm("e+"));
    }
    if jstr(&app, &["is_pass_ticket"]).as_deref() == Some("YES") {
        return Err(ExtractError::unavailable("e+: this URL is for a pass ticket instead of a player page"));
    }
    let channels: Vec<String> = json_after_re(&page, &rx(r"var\s+listChannels\s*="))
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .filter(|u| u.starts_with("http"))
        .collect();
    let is_live = state(&app)?;
    if channels.is_empty() {
        return Err(ExtractError::login("e+: no playlist on the player page; this event may not be accessible (a ticket holder's cookies are needed)"));
    }
    let formats = channels.iter().enumerate().map(|(i, u)| Format::hls(&format!("hls-{i}"), u)).collect();
    let id = jstr(&app, &["app_id"]).unwrap_or_else(|| "eplus".into());
    let ts = jstr(&app, &["event_datetime"]).and_then(|s| release_ts(&s));
    Ok(Extracted::Video(Media {
        title: jstr(&app, &["app_name"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "eplus".into(),
        webpage_url: final_url,
        description: jstr(&app, &["content"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        is_live: Some(is_live),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("https://live.eplus.jp/ex/player?ib=41K6Wzbr3PlcMD%2FOKHFlC%2FcZCe2Eaw7FK%2BpJS1ooUHki8d0vGSy2mYqxillQBe1dSnOxU%2B8%2FzXKls4XPBSb3vw%3D%3D"));
        assert_eq!(id("https://live.eplus.jp/sample").as_deref(), Some("sample"));
        assert_eq!(id("https://live.eplus.jp/2053935").as_deref(), Some("2053935"));
        assert!(!matches("https://eplus.jp/"));
        assert_eq!(release_ts("202107192300"), Some(1626703200));
    }

    #[test]
    fn states() {
        assert_eq!(state(&serde_json::json!({"delivery_status": "CONFIRMED_ARCHIVE"})).ok(), Some(false));
        assert!(state(&serde_json::json!({"delivery_status": "STOPPED", "archive_mode": "OFF"})).is_err());
    }
}
