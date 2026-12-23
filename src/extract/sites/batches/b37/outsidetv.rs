//! Outside TV (`www.outsidetv.com/<...>/play/<playlist>/<n>/<n>/<media>`): the last id is a JW Player media id,
//! handed to dx's JW Player extractor.

use super::common::re;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

fn media_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?outsidetv\.com/(?:[^/]+/)*?play/[a-zA-Z0-9]{8}/\d+/\d+/([a-zA-Z0-9]{8})").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    media_id(url).is_some()
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    let id = media_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    Ok(Extracted::Url { url: format!("https://cdn.jwplayer.com/v2/media/{id}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(media_id("http://www.outsidetv.com/category/snow/play/ZjQYboH6/1/10/Hdg0jukV/4").as_deref(), Some("Hdg0jukV"));
        assert_eq!(media_id("http://www.outsidetv.com/home/play/ZjQYboH6/1/10/Hdg0jukV/4").as_deref(), Some("Hdg0jukV"));
        assert!(!matches("https://www.outsidetv.com/category/snow"));
    }
}
