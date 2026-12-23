//! NZ Herald articles and video pages (`nzherald.co.nz/<section>/<slug>/<ARTICLEID>/`): the article's Brightcove
//! video, from a player iframe or `embedUrl` in the page, else from the page's `Fusion.globalContent` (its `video`,
//! or a `customVideo` embed looked up through the content API), handed to dx's Brightcove extractor.

use super::common::{cap, search};
use crate::extract::util::{enc, html_unescape, jstr, json_after};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::{json, Value};

const PLAYER: &str = "https://players.brightcove.net/1308227299001/S1BXZn8t_default/index.html?videoId=";

fn article_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?nzherald\.co\.nz/[\w/-]+/([A-Z0-9]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

/// A Brightcove player link the page names (an iframe, or a JSON-LD `embedUrl`).
fn embed_url(page: &str) -> Option<String> {
    search(
        page,
        &[
            r#"<iframe[^>]+src=["']((?:https?:)?//players\.brightcove\.net/\d+/[^/"']+/index\.html\?[^"']*videoId=[^"']+)["']"#,
            r#"embedUrl"\s*:\s*"(https?://players\.brightcove\.net/\d+/[^/"]+/index\.html\?[^"]*videoId=[^"]+)""#,
        ],
    )
    .map(|u| crate::extract::util::abs_url(&html_unescape(&u)))
}

/// The Brightcove id in Fusion metadata: `brightcoveId`, or the first `content_elements[].referent.id`.
fn bc_id(v: &Value) -> Option<String> {
    jstr(v, &["brightcoveId"]).or_else(|| v["content_elements"].as_array()?.iter().find_map(|e| jstr(e, &["referent", "id"])))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    if let Some(u) = embed_url(&page) {
        return Ok(Extracted::Url { url: u });
    }
    let fusion = json_after(&page, "Fusion.globalContent=")
        .or_else(|| json_after(&page, "Fusion.globalContent ="))
        .ok_or_else(|| ExtractError::parse("NZ Herald: no article metadata in the page"))?;
    let mut video = fusion.get("video").cloned().filter(|v| !v.is_null());
    if video.is_none() {
        if let Some(cid) = jstr(&fusion, &["customVideo", "embed", "id"]) {
            let q = json!({"id": cid, "site": "nzh"}).to_string();
            let api = format!("https://www.nzherald.co.nz/pf/api/v3/content/fetch/full-content-by-id?query={}&_website=nzh", enc(&q));
            video = http.get_json(&api, &[]).await.ok();
        }
    }
    let meta = video.as_ref().unwrap_or(&fusion);
    match bc_id(meta) {
        Some(bc) => Ok(Extracted::Url { url: format!("{PLAYER}{}", enc(&bc)) }),
        None if video.as_ref().is_some_and(|v| v.as_object().is_some_and(|o| o.is_empty())) => {
            Err(ExtractError::unavailable(format!("NZ Herald: article {id} has no video")))
        }
        None => Err(ExtractError::unavailable(format!("NZ Herald: no Brightcove video in article {id}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert_eq!(
            article_id("https://www.nzherald.co.nz/nz/queen-elizabeth-death-nz-public-holiday-announced-for-september-26/CEOPBSXO2JDCLNK3H7E3BIE2FA/").as_deref(),
            Some("CEOPBSXO2JDCLNK3H7E3BIE2FA")
        );
        assert!(matches("https://nzherald.co.nz/the-country/video/focus-nzs-first-mass-covid-19-vaccination-event/N5I7IL3BRFLZSD33TLDLYJDGK4/"));
        assert!(matches("https://www.nzherald.co.nz/the-vision-is-clear/news/tvic-damian-roper-planting-trees-an-addiction/AN2AAEPNRK5VLISDWQAJZB6ATQ"));
        assert!(!matches("https://www.nzherald.co.nz/"));
        assert_eq!(
            embed_url(r#"x "embedUrl":"https://players.brightcove.net/1308227299001/enb45B5M4_default/index.html?videoId=6315123873112", y"#).as_deref(),
            Some("https://players.brightcove.net/1308227299001/enb45B5M4_default/index.html?videoId=6315123873112")
        );
        assert_eq!(bc_id(&json!({"content_elements":[{"referent":{"id":"62"}}]})).as_deref(), Some("62"));
    }
}
