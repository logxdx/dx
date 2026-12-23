//! Z-aN (`zan-live.com/<lang>/live/play/<ticket>/<id>`): ticketed live streams and their archives. The play page
//! (signed in with a ticket, `--cookies`) carries the CSRF token, `vod-pct` and the player token; `getLiveStatus` says
//! whether it can play, and the `live-url` meta is the HLS master. Japan only for most events (GEO_BLOCKED, from the
//! page's error headline). yt-dlp's opt-in split of multi-angle videos (an ffmpeg crop per angle) is not ported: the
//! combined picture is downloaded.

use super::common::{attributes, clean_html, element_by_class, re};
use crate::extract::util::{jstr, meta, unix_from_iso, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const BASE: &str = "https://www.zan-live.com";

fn live_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?zan-live\.com/[^/?#]+/live/play/\d+/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    live_id(url).is_some()
}

/// The event detail page link (`.linkTxt` > `.d-flex align-items-center` anchor).
fn detail_link(html: &str) -> Option<String> {
    let block = element_by_class(html, "linkTxt")?;
    static A: OnceLock<regex::Regex> = OnceLock::new();
    let tag = re(&A, r#"<a\b[^>]*class="d-flex align-items-center"[^>]*>"#).find(&block)?;
    attributes(tag.as_str()).get("href").map(|h| url_join(&format!("{BASE}/"), h))
}

/// Whether the status answer allows playback: Err with the reason when it doesn't.
fn check_status(status: &Value) -> Result<()> {
    if status["isSuccess"].as_bool() != Some(true) {
        return Err(ExtractError::parse("Z-aN: the live status call failed"));
    }
    let r = &status["result"];
    if r["isFinished"].as_bool() != Some(false) {
        return Err(ExtractError::unavailable("Z-aN: this video is no longer available"));
    }
    if r["canPlay"].as_bool() != Some(true) {
        return Err(ExtractError::login("Z-aN: the ticket has expired"));
    }
    Ok(())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = live_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if let Some(err) = element_by_class(&html, "p-common_message__headline--error").map(|e| clean_html(&e)).filter(|e| !e.is_empty()) {
        return Err(ExtractError::new("GEO_BLOCKED", format!("Z-aN: {err} (most events play only in Japan; try --proxy)")));
    }
    let (Some(csrf), Some(pct), Some(token)) = (meta(&html, &["csrf-token"]), meta(&html, &["vod-pct"]), meta(&html, &["live-player-token"])) else {
        let why = if final_url.contains("/auth/login") { "sign in" } else { "sign in with a ticket for this event" };
        return Err(ExtractError::login(format!("Z-aN: {why} (pass --cookies)")));
    };
    let body = http
        .post_form(&format!("{BASE}/api/live/{id}/getLiveStatus"), &[("pct", pct.as_str()), ("token", token.as_str())], &[("X-Csrf-Token", csrf.as_str())])
        .await?;
    let status: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Z-aN: the live status call did not answer JSON"))?;
    check_status(&status)?;
    let is_live = status["result"]["isVod"].as_bool() != Some(true);
    let release = meta(&html, &["open-live-date"]).and_then(|d| unix_from_iso(&d));
    let srv = status["srvTime"].as_i64().unwrap_or(0);
    if is_live {
        if let Some(r) = release.filter(|r| srv < *r) {
            return Err(ExtractError::new("NOT_LIVE", format!("Z-aN: this livestream is scheduled to start at {} UTC", crate::extract::util::date_from_unix(r))));
        }
    }
    let m3u8 = meta(&html, &["live-url"]).ok_or_else(|| ExtractError::parse("Z-aN: no stream link on the play page"))?;
    let mut title = meta(&html, &["og:title"]).map(|t| clean_html(&t)).unwrap_or_else(|| id.clone());
    let mut description = None;
    if let Some(d) = detail_link(&html) {
        if let Ok((_, dh)) = http.get_text(&d, &[]).await {
            if let Some(t) = meta(&dh, &["og:title"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty()) {
                title = t;
            }
            description = element_by_class(&dh, "p-eventinfo__detail").or_else(|| element_by_class(&dh, "groupDetail")).map(|d| clean_html(&d)).filter(|d| !d.is_empty());
        }
    }
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "zan".into(),
        webpage_url: url.to_string(),
        description,
        timestamp: release,
        is_live: Some(is_live),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_status() {
        assert_eq!(live_id("https://www.zan-live.com/en/live/play/1797/663").as_deref(), Some("663"));
        assert_eq!(live_id("https://www.zan-live.com/ja/live/play/6910/4268").as_deref(), Some("4268"));
        assert!(!matches("https://www.zan-live.com/ja/live/detail/10000"));
        assert!(check_status(&json!({"isSuccess": true, "result": {"isFinished": false, "canPlay": true}})).is_ok());
        assert_eq!(check_status(&json!({"isSuccess": true, "result": {"isFinished": false, "canPlay": false}})).unwrap_err().code, "LOGIN_REQUIRED");
        assert_eq!(check_status(&json!({"isSuccess": true, "result": {"isFinished": true}})).unwrap_err().code, "VIDEO_UNAVAILABLE");
        let html = r#"<div class="linkTxt"><a class="d-flex align-items-center" href="/ja/live/detail/663">x</a></div>"#;
        assert_eq!(detail_link(html).as_deref(), Some("https://www.zan-live.com/ja/live/detail/663"));
    }
}
