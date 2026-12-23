//! Player FM podcast episodes (`player.fm/series/<show>/<episode>`), read from the page's own `.json` twin.

use super::common::{clean_html, podcast_format};
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Media, Result};
use serde_json::Value;

/// (show, episode) of an episode link.
fn parts(url: &str) -> Option<(String, String)> {
    if host(url) != "player.fm" {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    match p.as_slice() {
        [s, show, ep] if s == "series" && ok(show) && ok(ep) => Some((show.clone(), ep.clone())),
        [show, ep] if show != "series" && ok(show) && ok(ep) => Some((show.clone(), ep.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn media(d: &Value, page: &str, slug: &str) -> Result<Media> {
    let src = jstr(d, &["url"]).ok_or_else(|| ExtractError::unavailable("Player FM gave no audio for this episode"))?;
    let mut f = podcast_format("", &src);
    f.filesize = ju64(d, &["size"]);
    let id = d["id"].as_u64().map(|n| n.to_string()).unwrap_or_else(|| slug.to_string());
    let ts = d["publishedAt"].as_i64();
    Ok(Media {
        title: jstr(d, &["title"]).unwrap_or_else(|| slug.to_string()),
        id,
        extractor: "PlayerFm".into(),
        webpage_url: page.to_string(),
        description: jstr(d, &["description"]).map(|s| clean_html(&s)).filter(|s| !s.is_empty()),
        duration: jnum(d, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(d, &["series", "author"]).filter(|s| !s.is_empty()),
        playlist: jstr(d, &["series", "title"]),
        thumbnail: jstr(d, &["image", "url"]),
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (show, ep) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = if path_parts(url).len() == 3 {
        format!("https://player.fm/series/{show}/{ep}")
    } else {
        format!("https://player.fm/{show}/{ep}")
    };
    let d = http.get_json(&format!("{page}.json"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Player FM: no such episode"),
        _ => e,
    })?;
    Ok(Extracted::Video(media(&d, &page, &ep)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("https://player.fm/series/chapo-trap-house/movie-mindset-33-casino-feat-felix"));
        assert!(matches("https://player.fm/series/nbc-nightly-news-with-tom-llamas/thursday-april-17-2025"));
        assert!(!matches("https://player.fm/series/chapo-trap-house"));
        assert!(!matches("https://player.fm/"));
        assert!(!matches("https://example.com/series/a/b"));
    }

    #[test]
    fn parse() {
        let d = serde_json::json!({"id": 478606546, "title": "T", "url": "https://dts.podtrac.com/redirect.mp3/feeds.soundcloud.com/stream/x.mp3",
            "size": 10, "publishedAt": 1745406000, "duration": 6830, "series": {"author": "Chapo Trap House"}});
        let m = media(&d, "https://p", "s").unwrap();
        assert_eq!(m.id, "478606546");
        assert_eq!(m.formats[0].url, "https://feeds.soundcloud.com/stream/x.mp3");
        assert_eq!(m.formats[0].acodec.as_deref(), Some("mp3"));
        assert_eq!(m.upload_date.as_deref(), Some("20250423"));
        assert_eq!(m.uploader.as_deref(), Some("Chapo Trap House"));
    }
}
