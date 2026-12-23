//! PIA LIVE STREAM (`player.pia-live.jp/stream/<key>`): the player page names the programme; the PIA LIVE API's
//! player-tag list (a multipart POST with the web player's public key) answers the embed tag of the video player,
//! whose link is extracted next. Ended streams and streams not started yet say so.

use super::common::{attr, elements_by_class, re, search, text_by_class};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://api.pia-live.jp";
const PLAYER_ROOT: &str = "https://player.pia-live.jp/";
/// The key the web player sends with every API call.
const API_KEY: &str = "kfds)FKFps-dms9e";
const BOUNDARY: &str = "----dxPiaLiveFormBoundary7MA4YWxk";

fn video_key(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://player\.pia-live\.jp/stream/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_key(url).is_some()
}

/// A `var|const|let <name> = "<value>"` of the page's script.
fn js_var(html: &str, name: &str) -> Option<String> {
    search(html, &[&format!(r#"(?:var|const|let)\s+{name}\s*=\s*"([^"]+)""#), &format!(r#"(?:var|const|let)\s+{name}\s*=\s*'([^']+)'"#)])
}

fn multipart(fields: &[(&str, &str)]) -> String {
    let mut body = String::new();
    for (k, v) in fields {
        body.push_str(&format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
    }
    body.push_str(&format!("--{BOUNDARY}--\r\n"));
    body
}

/// The player link inside the API's `movie_one_tag` embed tag.
fn player_src(tags: &Value) -> Option<String> {
    let tag = jstr(tags, &["data", "movie_one_tag"])?;
    attr(&tag, "src").filter(|s| s.starts_with("http"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let key = video_key(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let program = js_var(&html, "programCode").ok_or_else(|| ExtractError::unavailable("PIA LIVE: no programme on this page"))?;
    if !elements_by_class(&html, "play-end").is_empty() {
        return Err(ExtractError::unavailable("PIA LIVE: the video is no longer available"));
    }
    if let Some(start) = text_by_class(&html, "play-waiting__date") {
        static RE: OnceLock<regex::Regex> = OnceLock::new();
        if let Some(c) = re(&RE, r"(\d{4}/\d{1,2}/\d{1,2})\([月火水木金土日]\)(\d{2}:\d{2})").captures(&start) {
            return Err(ExtractError::unavailable(format!("PIA LIVE: the video will be available after {} {} +09:00", &c[1], &c[2])));
        }
    }
    let ct = format!("multipart/form-data; boundary={BOUNDARY}");
    let tags = http
        .post_raw(
            &format!("{API}/perf/player-tag-list/{program}"),
            multipart(&[("play_url", &key), ("api_key", API_KEY)]),
            &[("Content-Type", &ct), ("Referer", PLAYER_ROOT)],
        )
        .await?;
    let src = player_src(&tags).ok_or_else(|| ExtractError::unavailable("PIA LIVE: no player for this stream"))?;
    Ok(Extracted::Url { url: src })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_parse() {
        assert_eq!(video_key("https://player.pia-live.jp/stream/4JagFBEIM14s_hK9aXHKf3k3F3bY5eoHFQxu6").as_deref(), Some("4JagFBEIM14s_hK9aXHKf3k3F3bY5eoHFQxu6"));
        assert!(!matches("https://player.pia-live.jp/"));
        assert_eq!(js_var("const programCode = '2431867_001';", "programCode").as_deref(), Some("2431867_001"));
        assert_eq!(js_var(r#"var articleCode="88f3";"#, "articleCode").as_deref(), Some("88f3"));
        let tags = json!({"data": {"movie_one_tag": "<iframe src=\"https://player.example/embed/abc?x=1&amp;y=2\" allow=\"autoplay\"></iframe>"}});
        assert_eq!(player_src(&tags).as_deref(), Some("https://player.example/embed/abc?x=1&y=2"));
        let body = multipart(&[("play_url", "k")]);
        assert!(body.contains("name=\"play_url\"\r\n\r\nk\r\n") && body.ends_with("--\r\n"));
    }
}
