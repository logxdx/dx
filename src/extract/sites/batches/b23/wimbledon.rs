//! Wimbledon videos (`wimbledon.com/<lang>/video/media/<Brightcove id>.html`): Brightcove videos of the club's
//! account, played by dx's Brightcove extractor, with the title and description of the site's content API when it
//! still knows the video.

use super::common::{brightcove_link, brightcove_media, re};
use crate::extract::util::{jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?wimbledon\.com/\w+/video/media/(\d+)\.html").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut m = brightcove_media(http, &brightcove_link("3506358525001", "default", &id)).await?;
    m.webpage_url = url.into();
    let api = format!("https://www.wimbledon.com/relatedcontent/rest/v2/wim_v1/en/content/wim_v1_{id}_en");
    if let Ok(meta) = http.get_json(&api, &[]).await {
        if let Some(t) = jstr(&meta, &["title"]).filter(|t| !t.trim().is_empty()) {
            m.title = t;
        }
        m.description = jstr(&meta, &["description"]).filter(|d| !d.is_empty() && d != "null").or(m.description);
        m.duration = jstr(&meta, &["metadata", "duration"]).and_then(|d| parse_duration(&d)).or(m.duration);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.wimbledon.com/en_GB/video/media/6330247525112.html").as_deref(), Some("6330247525112"));
        assert!(matches("https://www.wimbledon.com/es_Es/video/media/6308377909112.html"));
        assert!(!matches("https://www.wimbledon.com/en_GB/video/index.html"));
    }
}
