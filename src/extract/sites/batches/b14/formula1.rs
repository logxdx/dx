//! Formula 1 videos (`formula1.com/en/latest/video.<slug>.<id>.html`, which now redirects to
//! `formula1.com/en/video/<slug>.<id>`, also accepted): the id is a Brightcove video of F1's account, handed to dx's
//! Brightcove extractor with the player yt-dlp uses.

use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

fn video_id(url: &str) -> Option<String> {
    if host(url) != "formula1.com" {
        return None;
    }
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let name = match s.as_slice() {
        ["en", "latest", file] => file.strip_prefix("video.")?.strip_suffix(".html")?,
        ["en", "video", file] => file.strip_suffix(".html").unwrap_or(file),
        _ => return None,
    };
    let (slug, id) = name.rsplit_once('.')?;
    (!slug.is_empty() && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let bc = format!("https://players.brightcove.net/6057949432001/S1WMrhjlh_default/index.html?videoId={id}");
    Ok(Extracted::Url { url: crate::extract::util::smuggle_referer(&bc, url) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.formula1.com/en/latest/video.race-highlights-spain-2016.6060988138001.html").as_deref(), Some("6060988138001"));
        assert_eq!(video_id("https://www.formula1.com/en/video/race-highlights-spain-2016.6060988138001").as_deref(), Some("6060988138001"));
        assert_eq!(video_id("https://www.formula1.com/en/latest/article.x.123.html"), None);
        assert_eq!(video_id("https://www.formula1.com/en/video"), None);
    }
}
