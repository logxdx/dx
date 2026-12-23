//! This Old House (`thisoldhouse.com/<section>/<n>/<slug>`, `/ask-this-old-house/season-<n>/episode-<n>`, and the
//! older `/watch/`, `/how-to/`, `/tv-episode/` pages): the page's player is a Brightcove video (named directly, or by
//! the site's `/videos/brightcove/<id>` link, which redirects to the player) or, on older pages, a Zype video.
//! Insider (subscriber) videos answer LOGIN_REQUIRED unless `--cookies` carry a subscriber's session.

use super::common::{brightcove_media, re, zype_media};
use crate::extract::util::{path_parts, query_param, smuggle_referer};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(
        &RE,
        r"^https?://(?:www\.)?thisoldhouse\.com/(?:ask-this-old-house/season-\d+/episode-\d+|(?:watch|how-to|tv-episode|(?:[^/?#]+/)?\d+)/[^/?#]+)",
    )
    .is_match(url)
}

fn zype_iframe(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"<iframe[^>]+src=['"]((?:https?:)?//(?:www\.)?thisoldhouse\.(?:chorus\.build|com)/videos/zype/[0-9a-f]{24}[^'"]*)['"]"#)
        .captures(html)
        .map(|c| abs(&c[1]))
}

/// The page's Brightcove player link, or the site's `/videos/brightcove/<id>` link to it.
fn brightcove(html: &str) -> Option<String> {
    static RES: OnceLock<[regex::Regex; 2]> = OnceLock::new();
    let [direct, site] = RES.get_or_init(|| {
        [
            regex::Regex::new(r#"<iframe[^>]+src=['"]((?:https?:)?//players\.brightcove\.net/\d+/\w+/index\.html\?videoId=\d+)"#).unwrap(),
            // The iframe of older pages, or the `embedUrl` of the page's JSON-LD.
            regex::Regex::new(r"((?:https?:)?//(?:www\.)?thisoldhouse\.com/videos/brightcove/\d+)").unwrap(),
        ]
    });
    direct.captures(html).or_else(|| site.captures(html)).map(|c| abs(&c[1]))
}

fn abs(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u.to_string()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (final_url, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("This Old House: page not found"),
        _ => e,
    })?;
    // Insider content: the site says so, or sends a signed-out visitor to its front page.
    if html.contains("To Unlock This content") || path_parts(&final_url).is_empty() {
        return Err(ExtractError::login("This Old House: this video is only available for subscribers (try --cookies)"));
    }
    if let Some(z) = zype_iframe(&html) {
        let (resolved, _, _) = http.probe(&z, &[]).await?;
        static RE: OnceLock<regex::Regex> = OnceLock::new();
        let id = re(&RE, r"/embed/([0-9a-f]{24})").captures(&resolved).map(|c| c[1].to_string());
        let key = query_param(&resolved, "api_key");
        return match (id, key) {
            (Some(id), Some(key)) => Ok(Extracted::Video(zype_media(http, &id, &key, "ThisOldHouse", url).await?)),
            _ => Err(ExtractError::unavailable("This Old House: the Zype player link didn't resolve")),
        };
    }
    let mut link = brightcove(&html).ok_or_else(|| ExtractError::unavailable("This Old House: no video on this page"))?;
    if query_param(&link, "videoId").is_none() {
        link = http.probe(&link, &[]).await?.0;
    }
    let mut m = brightcove_media(http, &smuggle_referer(&link, url)).await?;
    m.webpage_url = url.into();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_players() {
        for u in [
            "https://www.thisoldhouse.com/furniture/21017078/how-to-build-a-storage-bench",
            "https://www.thisoldhouse.com/glen-ridge-generational/99537/s45-e17-multi-generational",
            "https://www.thisoldhouse.com/ask-this-old-house/season-24/episode-17",
            "https://www.thisoldhouse.com/watch/arlington-arts-crafts-arts-and-crafts-class-begins",
            "https://www.thisoldhouse.com/tv-episode/ask-toh-shelf-rough-electric",
            "https://www.thisoldhouse.com/how-to/how-to-build-storage-bench",
            "https://www.thisoldhouse.com/21113884/s41-e13-paradise-lost",
        ] {
            assert!(matches(u), "{u}");
        }
        assert!(!matches("https://www.thisoldhouse.com/furniture/how-to-build-a-storage-bench"));
        assert!(!matches("https://www.thisoldhouse.com/ask-this-old-house/season-24"));
        assert_eq!(
            brightcove(r#""embedUrl":"https://www.thisoldhouse.com/videos/brightcove/6325298523112","x""#).as_deref(),
            Some("https://www.thisoldhouse.com/videos/brightcove/6325298523112")
        );
        assert_eq!(
            brightcove(r#"<iframe src="//players.brightcove.net/6314471934001/default_default/index.html?videoId=1""#).as_deref(),
            Some("https://players.brightcove.net/6314471934001/default_default/index.html?videoId=1")
        );
        assert_eq!(
            zype_iframe(r#"<iframe src="https://www.thisoldhouse.com/videos/zype/5e33baec27d2e50001d5f52f">"#).as_deref(),
            Some("https://www.thisoldhouse.com/videos/zype/5e33baec27d2e50001d5f52f")
        );
    }
}
