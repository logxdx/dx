//! Liputan6 articles (`liputan6.com/<section>/read/<n>/<slug>`), as yt-dlp's Liputan6: the page's
//! `window.kmklabs.gtm` data names the Vidio video, handed to dx's Vidio extractor.

use super::common::rx;
use crate::extract::util::{jpath, json_after_re};
use crate::extract::{ExtractError, Extracted, Http, Result};

fn slug(url: &str) -> Option<String> {
    rx(r"^https?://www\.liputan6\.com/\w+/read/\d+/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let data = json_after_re(&page, &rx(r"window.kmklabs.gtm\s*="))
        .ok_or_else(|| ExtractError::parse("Liputan6: no page data"))?;
    let vid = jpath(&data, &["videos", "video_1", "video_id"])
        .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
        .ok_or_else(|| ExtractError::unavailable("Liputan6: this article has no video"))?;
    Ok(Extracted::Url { url: format!("https://www.vidio.com/watch/{vid}-{slug}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            slug("https://www.liputan6.com/news/read/5007510/video-duh-perawat-rs-di-medan-diduga-salah-berikan-obat-ke-pasien").as_deref(),
            Some("video-duh-perawat-rs-di-medan-diduga-salah-berikan-obat-ke-pasien")
        );
        assert!(!matches("https://www.liputan6.com/news"));
    }
}
