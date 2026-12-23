//! Bitmovin Streams (`streams.bitmovin.com/<id>`, `/embed`, `/share`): the player config names the HLS playlist.

use crate::extract::util::{host, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn stream_id(url: &str) -> Option<String> {
    if host(url) != "streams.bitmovin.com" {
        return None;
    }
    path_parts(url).into_iter().next().filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

pub fn matches(url: &str) -> bool {
    stream_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = stream_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let c = http.get_json(&format!("https://streams.bitmovin.com/{id}/config"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Bitmovin: no such stream"),
        _ => e,
    })?;
    let s = &c["sources"];
    let hls = jstr(s, &["hls"]).ok_or_else(|| ExtractError::unavailable("Bitmovin: this stream has no HLS source"))?;
    Ok(Extracted::Video(Media {
        title: jstr(s, &["title"]).unwrap_or_else(|| id.clone()),
        webpage_url: format!("https://streams.bitmovin.com/{id}/share"),
        thumbnail: jstr(s, &["poster"]),
        id,
        extractor: "Bitmovin".into(),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(stream_id("https://streams.bitmovin.com/cqkl1t5giv3lrce7pjbg/embed").as_deref(), Some("cqkl1t5giv3lrce7pjbg"));
        assert_eq!(stream_id("https://streams.bitmovin.com/cgl9rh94uvs51rqc8jhg/share").as_deref(), Some("cgl9rh94uvs51rqc8jhg"));
        assert_eq!(stream_id("https://streams.bitmovin.com/"), None);
        assert_eq!(stream_id("https://bitmovin.com/x"), None);
    }
}
