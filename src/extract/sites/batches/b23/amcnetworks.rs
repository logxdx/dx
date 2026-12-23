//! AMC Networks' sites (amc.com, bbcamerica.com, ifc.com, wetv.com, sundancetv.com): show videos and movies. The
//! page's `window.initialData` names the Brightcove account, player and video; locked videos have no video id (they
//! are DRM-protected now) and answer DRM_PROTECTED.

use super::common::{brightcove_link, page, re};
use crate::extract::util::{json_after, jstr};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?(?:amc|bbcamerica|ifc|(?:we|sundance)tv)\.com/(?:movies|shows(?:/[^/?#]+)+)/[^/?#&]+").is_match(url)
}

/// (account, player, video id) from the page.
fn player(html: &str) -> Result<(String, String, Option<String>)> {
    let data = json_after(html, "JSON.parse(String.raw`").ok_or_else(|| ExtractError::parse("AMC Networks: no page data"))?;
    let bc = &data["config"]["brightcove"];
    let account = jstr(bc, &["accountId"]).ok_or_else(|| ExtractError::parse("AMC Networks: no Brightcove account"))?;
    let player = jstr(bc, &["playerId"]).unwrap_or_else(|| "default".into());
    Ok((account, player, jstr(&data, &["initialData", "properties", "videoId"]).filter(|v| !v.is_empty())))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (_, html) = page(http, url, "AMC Networks").await?;
    let (account, player, video) = player(&html)?;
    let video = video.ok_or_else(|| ExtractError::drm("AMC Networks"))?;
    Ok(Extracted::Url { url: brightcove_link(&account, &player, &video) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        for u in [
            "https://www.amc.com/shows/dark-winds/videos/dark-winds-a-look-at-season-3--1072027",
            "http://www.bbcamerica.com/shows/the-hunt/full-episodes/season-1/episode-01-the-hardest-challenge",
            "http://www.wetv.com/shows/million-dollar-matchmaker/season-01/episode-06-the-dumped-dj-and-shallow-hal",
            "http://www.ifc.com/movies/chaos",
            "https://www.sundancetv.com/shows/riviera/full-episodes/season-1/episode-01-episode-1",
        ] {
            assert!(matches(u), "{u}");
        }
        assert!(!matches("https://www.amc.com/shows/dark-winds"));
        assert!(!matches("https://www.amc.com/movies"));
        let html = r#"<script>window.initialData = JSON.parse(String.raw`{"config":{"brightcove":{"accountId":"6240731308001","playerId":"5aEeiMRq4"}},"initialData":{"properties":{"videoId":"6369261343112"}}}`);</script>"#;
        assert_eq!(player(html).unwrap(), ("6240731308001".into(), "5aEeiMRq4".into(), Some("6369261343112".into())));
    }
}
