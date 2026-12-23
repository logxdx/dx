//! GMA Network full episodes (`gmanetwork.com/<section>/<show>/<id>/<slug>/video`), as yt-dlp's GMANetworkVideo:
//! the page names a YouTube video (`var YOUTUBE_VIDEO = '<id>'`); else the site's content API gives the YouTube or
//! Dailymotion id. Either is handed to dx's own extractor.

use super::common::{rx, search};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn ids(url: &str) -> Option<(String, String)> {
    let c = rx(r"^https?://(?:www)\.gmanetwork\.com/(?:\w+/){3}(\d+)/([\w-]+)/video").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (content_id, _) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    if let Some(yt) = search(&page, &[r#"var\s*YOUTUBE_VIDEO\s*=\s*['"]+([\w-]+)"#]) {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
    }
    let network = search(&page, &[r#"NETWORK_URL\s*=\s*['"]([^'"]+)"#])
        .ok_or_else(|| ExtractError::parse("GMA Network: no video on the page"))?;
    let data = http.get_json(&format!("{network}api/data/content/video/{content_id}"), &[]).await?;
    if let Some(yt) = jstr(&data, &["video_file"]).filter(|s| !s.is_empty()) {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
    }
    match jstr(&data, &["dailymotion_file"]).filter(|s| !s.is_empty()) {
        Some(dm) => Ok(Extracted::Url { url: format!("https://www.dailymotion.com/video/{dm}") }),
        None => Err(ExtractError::unavailable("GMA Network: this episode names no video")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = "https://www.gmanetwork.com/fullepisodes/home/running_man_philippines/168677/running-man-philippines-catch-the-thief-full-chapter-2/video?section=home";
        assert_eq!(ids(u).unwrap().0, "168677");
        assert!(matches("https://www.gmanetwork.com/fullepisodes/home/more_than_words/87059/more-than-words-full-episode-80/video?section=home"));
        assert!(!matches("https://www.gmanetwork.com/news/topstories/nation/123/x/story"));
    }
}
