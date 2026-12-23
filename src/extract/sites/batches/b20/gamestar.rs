//! GameStar and GamePro videos (`gamestar.de/videos/...,<id>.html`, `gamepro.de/videos/...`): the page's JSON-LD
//! `VideoObject` gives the metadata, the portal's `getVideoUrl.cfm` the MP4. Both sites sit behind a Cloudflare bot
//! check, which dx answers BLOCKED (pass `--cookies` from a browser session that opened the site).

use super::common::{page, re};
use crate::extract::util::{date_from_unix, json_ld, jstr, ju64, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

/// (site: "pro" or "star", id).
fn parts(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?game(pro|star)\.de/videos/.*,([0-9]+)\.html").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (site, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let name = if site == "pro" { "GamePro" } else { "GameStar" };
    let (_, html) = page(http, url, name).await?;
    let ld = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject").ok_or_else(|| ExtractError::unavailable(format!("{name}: no video on this page")))?;
    let title = jstr(&ld, &["name"]).map(|t| t.trim_end_matches(&format!(" - {name}")).to_string()).unwrap_or_else(|| id.clone());
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "GameStar".into(),
        webpage_url: url.to_string(),
        description: jstr(&ld, &["description"]),
        thumbnail: jstr(&ld, &["thumbnailUrl"]).or_else(|| jstr(&ld, &["thumbnailUrl", "0"])),
        duration: jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(&ld, &["interactionCount"]),
        formats: vec![Format::http("mp4", &format!("https://www.gamestar.de/_misc/videos/portal/getVideoUrl.cfm?premium=0&videoId={id}"), "mp4")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::parts;

    #[test]
    fn links() {
        assert_eq!(
            parts("http://www.gamestar.de/videos/trailer,3/hobbit-3-die-schlacht-der-fuenf-heere,76110.html"),
            Some(("star".into(), "76110".into()))
        );
        assert_eq!(
            parts("http://www.gamepro.de/videos/top-10-indie-spiele-fuer-nintendo-switch-video-tolle-nindies-games-zum-download,95316.html"),
            Some(("pro".into(), "95316".into()))
        );
        assert_eq!(parts("https://www.gamestar.de/artikel/x,3400000.html"), None);
    }
}
