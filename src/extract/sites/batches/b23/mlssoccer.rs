//! MLS and its clubs' sites (`mlssoccer.com/video/<slug>`, `lafc.com/video/...`, `torontofc.ca`, ...): the page's
//! video list (`data-options`) names the Brightcove account and video, played by dx's Brightcove extractor.

use super::common::{brightcove_link, page, re};
use crate::extract::util::{html_unescape, jstr};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;
use std::sync::OnceLock;

const DOMAINS: &str = r"(?:(?:cfmontreal|intermiamicf|lagalaxy|lafc|houstondynamofc|dcunited|atlutd|mlssoccer|fcdallas|columbuscrew|coloradorapids|fccincinnati|chicagofirefc|austinfc|nashvillesc|whitecapsfc|sportingkc|soundersfc|sjearthquakes|rsl|timbers|philadelphiaunion|orlandocitysc|newyorkredbulls|nycfc)\.com|torontofc\.ca|revolutionsoccer\.net)";

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, &format!(r"^https?://(?:www\.)?{DOMAINS}/video/#?[^/&$#?]+")).is_match(url)
}

/// The first video of the page's `data-options` list: (account, video id).
fn first_video(html: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let raw = re(&RE, r#"data-options="([^"]+)""#).captures(html)?;
    let v: Value = serde_json::from_str(&html_unescape(&raw[1])).ok()?;
    let item = &v["videoList"][0];
    let s = |k: &str| jstr(item, &[k]).or_else(|| item[k].as_u64().map(|n| n.to_string()));
    Some((s("accountId")?, s("videoId")?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (_, html) = page(http, url, "MLS").await?;
    let (account, video) = first_video(&html).ok_or_else(|| ExtractError::unavailable("MLS: no video on this page"))?;
    Ok(Extracted::Url { url: brightcove_link(&account, "default", &video) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        for u in [
            "https://www.mlssoccer.com/video/the-octagon-can-alphonso-davies-lead-canada-to-first-world-cup-since-1986#the-octagon",
            "https://www.torontofc.ca/video/highlights-toronto-fc-vs-cf-montreal-october-23-2021-x6733",
            "https://www.sjearthquakes.com/video/#highlights-austin-fc-vs-san-jose-earthquakes-june-19-2021",
            "https://www.revolutionsoccer.net/video/two-minute-highlights-revs-1-rapids-0-october-27-2021",
            "https://www.lafc.com/video/breaking-down-lafc-s-final-6-matches",
        ] {
            assert!(matches(u), "{u}");
        }
        assert!(!matches("https://www.mlssoccer.com/news/x"));
        assert!(!matches("https://www.example.com/video/x"));
        let html = r#"<div data-options="{&#xA;  &quot;videoList&quot;: [{&quot;videoId&quot;: &quot;6276033198001&quot;, &quot;accountId&quot;: &quot;5530036772001&quot;}]}">"#;
        assert_eq!(first_video(html), Some(("5530036772001".into(), "6276033198001".into())));
    }
}
