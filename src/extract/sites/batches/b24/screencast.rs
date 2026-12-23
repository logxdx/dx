//! TechSmith Screencast (`screencast.com/t/<id>`, which now redirects to `app.screencast.com/<id>`, also taken): the
//! file the page's player or `og:video` names.

use super::common::search;
use crate::extract::util::{host, html_title, html_unescape, meta, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric());
    match (h.as_str(), p.as_slice()) {
        ("screencast.com", [t, id, ..]) if t == "t" && ok(id) => Some(id.clone()),
        ("app.screencast.com", [id]) if ok(id) && id.len() >= 6 => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn query_value(q: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

fn video_url(page: &str) -> Option<String> {
    if let Some(u) = search(r#"(?s)<embed name="Video".*?src="([^"]+)""#, page) {
        return Some(html_unescape(&u));
    }
    let flash = search(r#"<param name="flashVars" value="([^"]+)""#, page)
        .or_else(|| search(r#"<param name="initParams" value="([^"]+)""#, page).map(|s| s.replace(',', "&")));
    if let Some(c) = flash.and_then(|f| query_value(&html_unescape(&f), "content")) {
        return Some(c);
    }
    let og = meta(page, &["og:video", "og:video:secure_url"]);
    if let Some(src) = og.as_deref().and_then(|o| search(r"src=(.*?)(?:$|&)", o)) {
        return Some(src);
    }
    if let Some(u) = search(r#"MediaContentUrl["']\s*:\s*["']([^"']+)["']"#, page) {
        return Some(u);
    }
    og
}

fn media(page: &str, id: &str, url: &str) -> Result<Media> {
    let v = video_url(page).ok_or_else(|| ExtractError::unavailable("Screencast: no video on this page (private or removed?)"))?;
    let title = meta(page, &["og:title"])
        .or_else(|| search(r"<b>Title:</b> ([^<]+)</div>", page).map(|t| html_unescape(&t)))
        .or_else(|| html_title(page))
        .unwrap_or_else(|| id.to_string());
    let ext = url_ext(&v).filter(|e| e.len() <= 4).unwrap_or_else(|| "mp4".into());
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "Screencast".into(),
        webpage_url: url.to_string(),
        description: meta(page, &["og:description", "description"]),
        thumbnail: meta(page, &["og:image"]),
        formats: vec![Format::http(&ext, &v, &ext)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Screencast: no such video"),
        _ => e,
    })?;
    Ok(Extracted::Video(media(&page, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("http://www.screencast.com/t/3ZEjQXlT").as_deref(), Some("3ZEjQXlT"));
        assert_eq!(video_id("http://screencast.com/t/aAB3iowa").as_deref(), Some("aAB3iowa"));
        assert_eq!(video_id("https://app.screencast.com/qpYDGgjdOfG6X").as_deref(), Some("qpYDGgjdOfG6X"));
        assert_eq!(video_id("https://app.screencast.com/login"), None);
        assert_eq!(video_id("http://www.screencast.com/"), None);
    }

    #[test]
    fn pages() {
        let p = r#"<meta property="og:title" content="Color"><meta property="og:video" content="https://cdn.screencast.com/uploads/a/C%20M-desktop.m4v?sv=1&amp;sig=x">"#;
        let m = media(p, "x", "https://u").unwrap();
        assert_eq!(m.formats[0].url, "https://cdn.screencast.com/uploads/a/C%20M-desktop.m4v?sv=1&sig=x");
        assert_eq!(m.formats[0].ext, "m4v");
        let p = r#"<param name="flashVars" value="content=http://content.screencast.com/a/b.mp4&amp;x=1">"#;
        assert_eq!(video_url(p).as_deref(), Some("http://content.screencast.com/a/b.mp4"));
    }
}
