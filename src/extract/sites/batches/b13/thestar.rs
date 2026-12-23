//! Toronto Star articles (`thestar.com/.../<slug>.html`): the article's main Brightcove video, handed to dx's
//! Brightcove player extractor (account 794267642001), or else the first Brightcove player the page embeds.

use super::common::{cap, search};
use crate::extract::util::{enc, html_unescape};
use crate::extract::{ExtractError, Extracted, Http, Result};

const ACCOUNT: &str = "794267642001";

pub fn matches(url: &str) -> bool {
    cap(r"^https?://(?:www\.)?thestar\.com/(?:[^/]+/)*(.+)\.html", url, "").is_some()
}

/// The Brightcove player link for the page's video.
fn brightcove(page: &str) -> Option<String> {
    if let Some(id) = search(page, &[r#"mainartBrightcoveVideoId["']?\s*:\s*["']?(\d+)"#]) {
        return Some(format!("https://players.brightcove.net/{ACCOUNT}/default_default/index.html?videoId={}", enc(&id)));
    }
    search(page, &[r#"(https?://players\.brightcove\.net/\d+/[^/"']+/index\.html\?[^"']*videoId=[^"'&]+[^"']*)"#]).map(|u| html_unescape(&u))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let bc = brightcove(&page).ok_or_else(|| ExtractError::unavailable("The Star: no video in this article"))?;
    Ok(Extracted::Url { url: bc })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert!(matches("http://www.thestar.com/life/2016/02/01/mankind-why-this-woman-started-a-men-s-skincare-line.html"));
        assert!(!matches("https://www.thestar.com/news/"));
        assert_eq!(
            brightcove("x = {mainartBrightcoveVideoId: \"4732393888001\"}").as_deref(),
            Some("https://players.brightcove.net/794267642001/default_default/index.html?videoId=4732393888001")
        );
        assert_eq!(
            brightcove(r#"<iframe src="https://players.brightcove.net/1/abc_default/index.html?videoId=5&amp;x=1">"#).as_deref(),
            Some("https://players.brightcove.net/1/abc_default/index.html?videoId=5&x=1")
        );
    }
}
