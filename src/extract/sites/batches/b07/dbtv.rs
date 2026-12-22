//! Dagbladet TV (`dagbladet.no/video/<id>`, `dagbladet.no/video/embed/<id>`, `dagbladet.no/video/<slug>/<id>`): an
//! 11-character id is a YouTube video, an 8-character one a JW Player media; both go to dx's extractors for them.

use super::common::jw_url;
use crate::extract::util::path_parts;
use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn is_id(s: &str) -> bool {
    (s.len() == 11 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')) || (s.len() == 8 && s.chars().all(|c| c.is_ascii_alphanumeric()))
}

fn video_id(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "dagbladet.no" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["video", id] if is_id(id) => Some(id.to_string()),
        ["video", _, id] if is_id(id) => Some(id.to_string()),
        _ => None,
    }
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let url = if id.len() == 11 { format!("https://www.youtube.com/watch?v={id}") } else { jw_url(&id) };
    Ok(Extracted::Url { url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://www.dagbladet.no/video/PynxJnNWChE/").as_deref(), Some("PynxJnNWChE"));
        assert_eq!(video_id("https://www.dagbladet.no/video/embed/xlGmyIeN9Jo/?autoplay=false").as_deref(), Some("xlGmyIeN9Jo"));
        assert_eq!(video_id("https://www.dagbladet.no/video/truer-iran-bor-passe-dere/PalfB2Cw").as_deref(), Some("PalfB2Cw"));
        assert!(video_id("https://www.dagbladet.no/nyheter/rekordstort-russisk-angrep/83325693").is_none());
        assert!(video_id("https://www.dagbladet.no/video/").is_none());
    }
}
