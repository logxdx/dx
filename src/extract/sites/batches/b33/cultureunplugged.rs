//! Culture Unplugged (`cultureunplugged.com/documentary/watch-online/play/<id>/<slug>`, also `/play/<id>`): a
//! documentary's MP4 and metadata from the site's `movie-data/cu-<id>.json`.

use super::common::cap;
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?cultureunplugged\.com/(?:documentary/watch-online/)?play/(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn media_from(d: &Value, id: &str, url: &str) -> Option<Media> {
    let u = jstr(d, &["url"]).filter(|u| u.starts_with("http"))?;
    let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
    let thumbnails: Vec<Thumbnail> = ["small", "large"]
        .iter()
        .filter_map(|s| jstr(d, &[format!("{s}_thumb").as_str()]).map(|url| Thumbnail { url, width: None, height: None }))
        .collect();
    Some(Media {
        id: id.to_string(),
        title: jstr(d, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "CultureUnplugged".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["synopsis"]),
        uploader: jstr(d, &["producer"]),
        duration: jnum(d, &["duration"]),
        view_count: jnum(d, &["views"]).map(|n| n as u64),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats: vec![Format::http(&ext, &u, &ext)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://www.cultureunplugged.com/movie-data/cu-{id}.json"), &[]).await?;
    let m = media_from(&d, &id, url).ok_or_else(|| ExtractError::unavailable("Culture Unplugged: no video file for this film"))?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(video_id("http://www.cultureunplugged.com/documentary/watch-online/play/53662/The-Next--Best-West").as_deref(), Some("53662"));
        assert_eq!(video_id("http://www.cultureunplugged.com/documentary/watch-online/play/53662").as_deref(), Some("53662"));
        assert_eq!(video_id("https://www.cultureunplugged.com/play/53662").as_deref(), Some("53662"));
        assert!(!matches("https://www.cultureunplugged.com/documentaries/"));
    }

    #[test]
    fn data() {
        let m = media_from(&json!({"url": "https://s3.amazonaws.com/b/lg/X_53662.mp4", "title": "The Next, Best West", "duration": "2203", "producer": "C", "large_thumb": "https://t/l.jpg"}), "53662", "u").unwrap();
        assert_eq!(m.duration, Some(2203.0));
        assert_eq!(m.formats[0].ext, "mp4");
        assert_eq!(m.thumbnail.as_deref(), Some("https://t/l.jpg"));
    }
}
