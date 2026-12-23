//! Bundesliga videos (`bundesliga.com/<lang>/bundesliga/videos...?vid=<JW id>`): the `vid` is a JW Player media id,
//! played through dx's JW Player support.

use super::common::{jw_media, re};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?bundesliga\.com/[a-z]{2}/bundesliga/videos(?:/[^?]+)?\?vid=([a-zA-Z0-9]{8})").captures(url)?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    Ok(Extracted::Video(jw_media(http, &id, "Bundesliga", url).await?))
}

#[cfg(test)]
mod tests {
    use super::video_id;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.bundesliga.com/en/bundesliga/videos?vid=bhhHkKyN").as_deref(), Some("bhhHkKyN"));
        assert_eq!(video_id("https://www.bundesliga.com/en/bundesliga/videos/latest-features/T8IKc8TX?vid=ROHjs06G").as_deref(), Some("ROHjs06G"));
        assert_eq!(video_id("https://www.bundesliga.com/en/bundesliga/videos/goals?vid=mOG56vWA").as_deref(), Some("mOG56vWA"));
        assert_eq!(video_id("https://www.bundesliga.com/en/bundesliga/videos"), None);
    }
}
