//! Inc. (`inc.com/<section>/<slug>.html`): the page's Kaltura player, handed to dx's Kaltura extractor. Inc. sits
//! behind DataDome, whose bot check dx answers with BLOCKED (`--cookies` from a browser session helps).

use crate::extract::sites::kaltura;
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

const DEFAULT_PARTNER: &str = "1034971";

pub fn matches(url: &str) -> bool {
    host(url) == "inc.com" && {
        let p = path_parts(url);
        p.len() >= 2 && p.last().is_some_and(|s| s.ends_with(".html") && s.len() > 5)
    }
}

/// (partner id, entry id) of the page's Kaltura player.
fn kaltura_ids(html: &str) -> Option<(String, String)> {
    static PARTNER: OnceLock<Regex> = OnceLock::new();
    static DIV: OnceLock<Regex> = OnceLock::new();
    static VIDEOS: OnceLock<Regex> = OnceLock::new();
    let partner = PARTNER
        .get_or_init(|| Regex::new(r#"var\s+_?bizo_data_partner_id\s*=\s*["'](\d+)"#).unwrap())
        .captures(html)
        .map(|c| c[1].to_string())
        .unwrap_or(DEFAULT_PARTNER.into());
    let entry = DIV
        .get_or_init(|| Regex::new(r#"id=["']kaltura_player_([^"']+)["']"#).unwrap())
        .captures(html)
        .map(|c| c[1].to_string())
        .or_else(|| {
            let v = crate::extract::util::json_after_re(html, VIDEOS.get_or_init(|| Regex::new(r"pageInfo\.videos\s*=\s*").unwrap()))?;
            let first = if v.is_array() { v[0].clone() } else { v };
            crate::extract::util::jstr(&first, &["vid_kaltura_id"])
        })?;
    Some((partner, entry))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    // DataDome's interstitial (served with a 200 to some clients).
    if html.contains("captcha-delivery.com") || (html.len() < 4000 && html.contains("var dd={")) {
        return Err(ExtractError::blocked("inc.com"));
    }
    if let Some((partner, entry)) = kaltura_ids(&html) {
        return Ok(Extracted::Url { url: kaltura::canonical(&partner, &entry) });
    }
    // Newer pages: a player dx knows, named in an iframe or the page's VideoObject.
    if let Some(u) = other_player(&html) {
        return Ok(Extracted::Url { url: u });
    }
    let title = crate::extract::util::html_title(&html).unwrap_or_default();
    Err(ExtractError::unavailable(format!("Inc.: no video on this page ({title})")))
}

/// A JW Player, Brightcove, YouTube or Kaltura link on the page, or a VideoObject's `embedUrl`/`contentUrl`.
fn other_player(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(https?:)?//(?:cdn\.jwplayer\.com/(?:v2/media|players|previews)/[\w-]+|players\.brightcove\.net/\d+/[^"'\s]+videoId=\d+|www\.youtube(?:-nocookie)?\.com/embed/[\w-]{11}|[\w.]*kaltura\.com/[^"'\s]+entry_id[=/][\w]+)"#).unwrap()
    });
    if let Some(m) = re.find(html) {
        let u = crate::extract::util::html_unescape(m.as_str());
        return Some(if u.starts_with("//") { format!("https:{u}") } else { u });
    }
    crate::extract::util::json_ld(html)
        .iter()
        .filter(|v| crate::extract::util::jstr(v, &["@type"]).as_deref() == Some("VideoObject"))
        .find_map(|v| crate::extract::util::jstr(v, &["embedUrl"]).or_else(|| crate::extract::util::jstr(v, &["contentUrl"])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_ids() {
        assert!(matches("http://www.inc.com/tip-sheet/bill-gates-says-these-5-books-will-make-you-smarter.html"));
        assert!(matches("http://www.inc.com/video/david-whitford/founders-forum-tripadvisor-steve-kaufer-most-enjoyable-moment-for-entrepreneur.html"));
        assert!(!matches("https://www.inc.com/oscar-raymundo"));
        assert!(!matches("https://www.inc.com/x.html"));
        assert_eq!(kaltura_ids(r#"<div id="kaltura_player_1_kqs38cgm"></div>"#), Some(("1034971".into(), "1_kqs38cgm".into())));
        assert_eq!(
            kaltura_ids(r#"var _bizo_data_partner_id = "1234"; pageInfo.videos = [{"vid_kaltura_id":"1_wqig47aq"}];"#),
            Some(("1234".into(), "1_wqig47aq".into()))
        );
        assert!(kaltura::matches(&kaltura::canonical("1034971", "1_kqs38cgm")));
        assert_eq!(other_player(r#"<iframe src="//cdn.jwplayer.com/players/zH4jZaR5-abc.html">"#).as_deref(), Some("https://cdn.jwplayer.com/players/zH4jZaR5-abc"));
        assert_eq!(
            other_player(r#"<script type="application/ld+json">{"@type":"VideoObject","contentUrl":"https://v/a.mp4"}</script>"#).as_deref(),
            Some("https://v/a.mp4")
        );
    }
}
