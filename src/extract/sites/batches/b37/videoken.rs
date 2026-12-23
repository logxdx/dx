//! VideoKen's player for SlidesLive talks (`player.videoken.com/embed/slideslive-<id>`): handed to dx's SlidesLive
//! extractor as an embed with VideoKen as the embedding page (SlidesLive checks it for embed-only talks).

use super::common::re;
use crate::extract::util::enc;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://player\.videoken\.com/embed/slideslive-(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn slideslive_url(id: &str, referer: &str) -> String {
    let host = url::Url::parse(referer).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    format!("https://slideslive.com/embed/{id}?embed_parent_url={}&embed_container_origin={}", enc(referer), enc(&format!("https://{host}")))
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    Ok(Extracted::Url { url: slideslive_url(&id, url) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://player.videoken.com/embed/slideslive-38968434").as_deref(), Some("38968434"));
        assert!(!matches("https://player.videoken.com/embed/other-1"));
        let u = slideslive_url("38968434", "https://player.videoken.com/embed/slideslive-38968434");
        assert_eq!(crate::extract::util::query_param(&u, "embed_container_origin").as_deref(), Some("https://player.videoken.com"));
        assert!(u.starts_with("https://slideslive.com/embed/38968434?"));
    }
}
