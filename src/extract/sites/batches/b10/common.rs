//! Small helpers the batch-10 sites share.

use crate::extract::util::{json_at, unix_from_iso};
use crate::extract::{ExtractError, Http};
use serde_json::Value;

/// The value of cookie `name` that `--cookies` holds for `url` (never printed).
pub fn cookie(http: &Http, url: &str, name: &str) -> Option<String> {
    http.cookie_header(url)?
        .split("; ")
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// Seconds since 1970 of an ISO 8601 time, also with a `-0400` offset (no colon) that `unix_from_iso` misreads.
pub fn iso_ts(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() > 5 && matches!(b[b.len() - 5], b'+' | b'-') && b[b.len() - 4..].iter().all(u8::is_ascii_digit) && s.contains('T') {
        let (head, off) = s.split_at(s.len() - 4);
        return unix_from_iso(&format!("{head}{}:{}", &off[..2], &off[2..]));
    }
    unix_from_iso(s)
}

/// A Next.js page's `__NEXT_DATA__` JSON.
pub fn next_data(html: &str) -> Option<Value> {
    let i = html.find("id=\"__NEXT_DATA__\"")?;
    let start = i + html[i..].find('>')? + 1;
    json_at(html, start)
}

/// A "Client Challenge" interstitial (Fastly's bot check: `/_fs-ch-` assets) instead of the page.
pub fn is_challenge(html: &str) -> bool {
    html.contains("<title>Client Challenge</title>") || (html.len() < 20_000 && html.contains("/_fs-ch-"))
}

/// The page, or BLOCKED when a bot check answered instead.
pub async fn page(http: &Http, url: &str, site: &str) -> Result<(String, String), ExtractError> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if is_challenge(&html) {
        return Err(ExtractError::blocked(site));
    }
    Ok((final_url, html))
}

/// The YouTube watch link of a video id or of any YouTube link.
pub fn youtube_watch(id_or_url: &str) -> Option<String> {
    use crate::extract::sites::youtube;
    if id_or_url.contains('/') && !youtube::matches(id_or_url) {
        return None;
    }
    youtube::video_id(id_or_url).map(|id| format!("https://www.youtube.com/watch?v={id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_links() {
        assert_eq!(iso_ts("2014-07-21T22:10:00-0400"), Some(1405995000));
        assert_eq!(iso_ts("2014-07-22T02:10:00Z"), Some(1405995000));
        assert_eq!(youtube_watch("6hzrDeceEKc").as_deref(), Some("https://www.youtube.com/watch?v=6hzrDeceEKc"));
        assert_eq!(
            youtube_watch("https://www.youtube.com/watch?v=6hzrDeceEKc").as_deref(),
            Some("https://www.youtube.com/watch?v=6hzrDeceEKc")
        );
        assert_eq!(youtube_watch("https://vimeo.com/1"), None);
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"a":1}}</script>"#;
        assert_eq!(next_data(html).unwrap()["props"]["a"], 1);
        assert!(is_challenge("<title>Client Challenge</title>"));
    }
}
