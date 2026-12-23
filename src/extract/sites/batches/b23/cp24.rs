//! CP24 (Bell Media's Toronto news channel): news pages with a video (`cp24.com/news/...`) and the video pages of
//! today's site (`cp24.com/video/<yyyy>/<mm>/<dd>/<slug>/`). The page names its 9c9media clip (`getAuthStates("<id>",
//! "<destination>")` on old pages, the clip's `axisId` on today's), played through Bell Media's content API; some
//! clips play only in Canada.

use super::common::{ninecninemedia, page, re};
use crate::extract::util::meta;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?cp24\.com/(?:news/[^?#]+|video/\d{4}/\d{2}/\d{2}/[^/?#]+)").is_match(url)
}

/// (clip id, destination) the page plays.
fn clip(html: &str) -> Option<(String, String)> {
    static AUTH: OnceLock<regex::Regex> = OnceLock::new();
    static AXIS: OnceLock<regex::Regex> = OnceLock::new();
    static DEST: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&AUTH, r#"getAuthStates\("([^"]+)",\s?"([^"]+)"\);"#).captures(html) {
        return Some((c[1].split(',').next().unwrap_or("").to_string(), c[2].to_string()));
    }
    let id = re(&AXIS, r#"axisId(?:"|\\"|&quot;)\s*:\s*(?:"|\\"|&quot;)?(\d{5,})"#).captures(html)?[1].to_string();
    let dest = re(&DEST, r"destination=([a-z0-9_]+)").captures(html).map(|c| c[1].to_string()).unwrap_or_else(|| "cp24_web".into());
    Some((id, dest))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !matches(url) {
        return Err(ExtractError::unsupported(url));
    }
    let (_, html) = page(http, url, "CP24").await?;
    let (id, dest) = clip(&html).ok_or_else(|| ExtractError::unavailable("CP24: no video on this page"))?;
    let mut m = ninecninemedia(http, &dest, &id, "CP24", url).await?;
    m.extractor = "cp24".into();
    // The clip's own name is a file name (`cp24261215_0940_TheOfficeMovers`); the page's headline reads better.
    if let Some(t) = meta(&html, &["og:title"]) {
        m.title = t;
    }
    if let Some(d) = meta(&html, &["og:description", "description"]) {
        m.description = Some(d);
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_clips() {
        assert!(matches("https://www.cp24.com/news/video-shows-atm-being-ripped-out-of-business-by-pickup-truck-driver-in-mississauga-1.5676877"));
        assert!(matches("https://www.cp24.com/video/2026/12/15/office-movers-is-back-for-season-3/"));
        assert!(!matches("https://www.cp24.com/video/shows/cp24-breakfast"));
        assert!(!matches("https://www.cp24.com/"));
        assert_eq!(clip(r#"getAuthStates("2328005", "cp24_web");"#), Some(("2328005".into(), "cp24_web".into())));
        assert_eq!(clip(r#"{"axisId":"3514466","x":1} src="...?destination=cp24_web&language=EN""#), Some(("3514466".into(), "cp24_web".into())));
    }
}
