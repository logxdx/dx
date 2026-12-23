//! Ku6 (`v.ku6.com/show/<id>.html`): the page's title and the player's `fetchVideo4Player` JSON with the file link.
//! (v.ku6.com no longer resolves; ported from yt-dlp as is.)

use super::common::cap;
use crate::extract::util::{html_unescape, jstr, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://v\.ku6\.com/show/([a-zA-Z0-9\-_]+)(?:\.)*html", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let title = cap(r"<h1 title=.*>(.*?)</h1>", &html, "").map(|t| html_unescape(t.trim())).unwrap_or_else(|| id.clone());
    let v = http.get_json(&format!("http://v.ku6.com/fetchVideo4Player/{id}.html"), &[]).await?;
    let f = jstr(&v, &["data", "f"]).filter(|f| f.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Ku6: no video file"))?;
    let ext = url_ext(&f).unwrap_or_else(|| "mp4".into());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "Ku6".into(),
        webpage_url: url.to_string(),
        formats: vec![Format::http("http", &f, &ext)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("http://v.ku6.com/show/JG-8yS14xzBr4bCn1pu0xw...html").as_deref(), Some("JG-8yS14xzBr4bCn1pu0xw"));
        assert_eq!(super::video_id("http://v.ku6.com/show/abc.html").as_deref(), Some("abc"));
        assert!(!super::matches("http://www.ku6.com/"));
    }
}
