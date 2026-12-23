//! OneFootball videos (`onefootball.com/<lang>/video/<slug>-<id>`): the page names its JW Player media (an HLS
//! manifest link); the formats come from JW's public feed, the title and description from the page's JSON-LD.

use super::common::{jw_media, page, re};
use crate::extract::util::{host, json_ld, jstr, path_parts, unix_from_iso, date_from_unix};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    if host(url) != "onefootball.com" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [lang, "video", slug, ..] if lang.len() == 2 && lang.chars().all(|c| c.is_ascii_lowercase()) => {
            let (_, id) = slug.rsplit_once('-')?;
            (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn jw_id(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"https://cdn\.jwplayer\.com/manifests/(\w+)\.m3u8").captures(html).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, "OneFootball").await?;
    let jw = jw_id(&html).ok_or_else(|| ExtractError::unavailable("OneFootball: no video on this page"))?;
    let mut m = jw_media(http, &jw, "OneFootball", url).await?;
    if let Some(ld) = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject") {
        if let Some(t) = jstr(&ld, &["name"]) {
            m.title = t;
        }
        m.description = jstr(&ld, &["description"]).or(m.description);
        if let Some(ts) = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d)) {
            m.timestamp = Some(ts);
            m.upload_date = Some(date_from_unix(ts));
        }
    }
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://onefootball.com/en/video/highlights-fc-zuerich-3-3-fc-basel-34012334").as_deref(), Some("34012334"));
        assert_eq!(video_id("https://onefootball.com/de/video/klopp-fumes-at-var-decisions-in-west-ham-defeat-34041020?x=1").as_deref(), Some("34041020"));
        assert!(!matches("https://onefootball.com/en/news/klopp-34041020"));
        assert!(!matches("https://onefootball.com/en/video/alonso-responds"));
        assert_eq!(jw_id(r#"src="https://cdn.jwplayer.com/manifests/Y2VtcWAT.m3u8""#).as_deref(), Some("Y2VtcWAT"));
    }
}
