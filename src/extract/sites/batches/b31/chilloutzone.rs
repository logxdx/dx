//! Chilloutzone (`chilloutzone.net/video/<slug>.html`): the page's base64 `cozVidData` names the site's own MP4, or
//! a YouTube or Vimeo video when the page prefers that ("native" source priority).

use super::common::{clean_html, search};
use crate::extract::util::{abs_url, base64_decode, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "chilloutzone.net" {
        return None;
    }
    match path_parts(url).as_slice() {
        [v, page] if v == "video" => {
            let id = page.strip_suffix(".html")?;
            (!id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')).then(|| id.to_string())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// What the video data points at: the hosting platform's page, or the site's own file.
fn resolve(info: &Value, id: &str, url: &str) -> Result<Extracted> {
    let media_url = jstr(info, &["mediaUrl"]).filter(|u| !u.is_empty());
    let platform = jstr(info, &["nativePlatform"]);
    if platform.is_some() && jstr(info, &["sourcePriority"]).as_deref() == Some("native") {
        let native = jstr(info, &["nativeVideoId"]).ok_or_else(|| ExtractError::parse("Chilloutzone: no native video id"))?;
        match platform.as_deref() {
            Some("youtube") => return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={native}") }),
            Some("vimeo") => return Ok(Extracted::Url { url: format!("https://vimeo.com/{native}") }),
            _ => {}
        }
    }
    let Some(media_url) = media_url else {
        return Err(ExtractError::unavailable("Chilloutzone: no video file on this page"));
    };
    let mut f = Format::http("mp4", &abs_url(&media_url), "mp4");
    f.width = jnum(info, &["videoWidth"]).map(|x| x as u32);
    f.height = jnum(info, &["videoHeight"]).map(|x| x as u32);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(info, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Chilloutzone".into(),
        webpage_url: url.to_string(),
        description: jstr(info, &["description"]).and_then(|d| clean_html(&d)),
        duration: jnum(info, &["videoLength"]).map(|d| d.trunc()),
        formats: vec![f],
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let b64 = search(&html, &[r#"var cozVidData\s*=\s*"([^"]+)""#]).ok_or_else(|| ExtractError::unavailable("Chilloutzone: no video on this page"))?;
    let info: Value = base64_decode(&b64)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| ExtractError::parse("Chilloutzone: unreadable video data"))?;
    resolve(&info, &id, &page_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.chilloutzone.net/video/enemene-meck-alle-katzen-weg.html").as_deref(), Some("enemene-meck-alle-katzen-weg"));
        assert!(!matches("https://www.chilloutzone.net/video/"));
        assert!(!matches("https://www.chilloutzone.net/bilder/x.html"));
    }

    #[test]
    fn data() {
        let own: Value = serde_json::from_str(r#"{"videoWidth":640,"videoHeight":360,"nativeVideoId":"o5y_wRu7csc","sourcePriority":"coz","nativePlatform":"youtube","videoLength":24.45,"mediaUrl":"//cdn33.chilloutzone.net/a.mp4","title":"Enemene","description":"Ist <a href=\"x\">das</a>?"}"#).unwrap();
        let Extracted::Video(m) = resolve(&own, "e", "u").unwrap() else { panic!() };
        assert_eq!(m.formats[0].url, "https://cdn33.chilloutzone.net/a.mp4");
        assert_eq!(m.duration, Some(24.0));
        assert_eq!(m.description.as_deref(), Some("Ist das?"));
        let yt: Value = serde_json::from_str(r#"{"nativeVideoId":"1YVQaAgHyRU","sourcePriority":"native","nativePlatform":"youtube","mediaUrl":"//x/a.mp4"}"#).unwrap();
        let Extracted::Url { url } = resolve(&yt, "e", "u").unwrap() else { panic!() };
        assert_eq!(url, "https://www.youtube.com/watch?v=1YVQaAgHyRU");
    }
}
