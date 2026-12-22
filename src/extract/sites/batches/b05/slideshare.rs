//! SlideShare (`slideshare.net/<user>/<slug>`, `slideshare.net/slideshow/<slug>/<id>`): the video of a video
//! upload. Presentations (slides) are not media, so they answer "unsupported", as yt-dlp does.

use super::common::{search, search_html};
use crate::extract::util::{host, jstr, json_after, json_after_re, meta, path_parts, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    host(url) == "slideshare.net" && path_parts(url).len() >= 2
}

/// The slideshow object: the old page's `$.extend(..., slideshare_object, {...})`, or the Next.js page's
/// `props.pageProps.slideshow`.
fn slideshow(html: &str) -> Option<(Value, bool)> {
    if let Some(i) = html.find("slideshare_object,") {
        if let Some(v) = json_after(&html[i..], "slideshare_object,") {
            return Some((v, true));
        }
    }
    static NEXT: OnceLock<Regex> = OnceLock::new();
    let re = NEXT.get_or_init(|| Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap());
    let next = json_after_re(html, re)?;
    Some((next.pointer("/props/pageProps/slideshow")?.clone(), false))
}

/// The video link and its extension.
fn video_url(info: &Value, old: bool) -> Option<(String, String)> {
    if old {
        let doc = jstr(info, &["doc"])?;
        let bucket = jstr(info, &["jsplayer", "video_bucket"])?;
        let ext = jstr(info, &["jsplayer", "video_extension"]).unwrap_or_else(|| "mp4".into());
        return Some((url_join(&bucket, &format!("{doc}-SD.{ext}")), ext));
    }
    // The newer page names it differently from one release to the next: any media link it carries.
    let text = info.to_string();
    let u = search(&text, &[r#""(https?://[^"]+\.(?:mp4|m3u8|webm)(?:\?[^"]*)?)""#])?;
    let ext = if u.contains(".m3u8") { "m3u8" } else if u.contains(".webm") { "webm" } else { "mp4" };
    Some((u, ext.into()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html) = http.get_text(url, &[]).await?;
    let (info, old) = slideshow(&html).ok_or_else(|| ExtractError::unavailable("SlideShare: no slideshow on this page"))?;
    let ss = if old { info["slideshow"].clone() } else { info.clone() };
    let ty = jstr(&ss, &["type"]).unwrap_or_default();
    if ty != "video" {
        return Err(ExtractError::new(
            "UNSUPPORTED_URL",
            format!("SlideShare: this is a {} (slides), not a video", if ty.is_empty() { "presentation" } else { &ty }),
        ));
    }
    let (vurl, ext) = video_url(&info, old).ok_or_else(|| ExtractError::parse("SlideShare: no video link in the page"))?;
    let format = if ext == "m3u8" { Format::hls("hls", &vurl) } else { Format::http("sd", &vurl, &ext) };
    let description = search_html(&html, &[r#"(?s)id="slideshow-description-paragraph"[^>]*>(.*?)</"#, r#"(?s)<p[^>]+itemprop="description"[^>]*>(.+?)</p>"#])
        .or_else(|| jstr(&ss, &["description"]))
        .or_else(|| meta(&html, &["og:description"]));
    let id = jstr(&ss, &["id"]).unwrap_or_else(|| path_parts(&page).last().cloned().unwrap_or_default());
    Ok(Extracted::Video(Media {
        title: jstr(&ss, &["title"]).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "slideshare".into(),
        webpage_url: page,
        thumbnail: jstr(&ss, &["pin_image_url"]).or_else(|| jstr(&ss, &["thumbnail"])),
        uploader: jstr(&ss, &["username"]),
        description,
        formats: vec![format],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_objects() {
        assert!(matches("http://www.slideshare.net/Dataversity/keynote-presentation-managing-scale-and-complexity"));
        assert!(matches("https://www.slideshare.net/slideshow/medical-records-ppt/35596513"));
        assert!(!matches("https://www.slideshare.net/Dataversity"));
        let old = r#"<script>$.extend(true, slideshare_object, {"doc":"keynote-130827","slideshow":{"id":25665706,"type":"video","title":"Managing Scale"},"jsplayer":{"video_bucket":"https://vcdn.slideshare.net/","video_extension":"mp4"}});</script>"#;
        let (info, is_old) = slideshow(old).unwrap();
        assert!(is_old);
        assert_eq!(video_url(&info, true), Some(("https://vcdn.slideshare.net/keynote-130827-SD.mp4".into(), "mp4".into())));
        let next = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"slideshow":{"id":"1","type":"presentation","title":"T"}}}}</script>"#;
        let (info, is_old) = slideshow(next).unwrap();
        assert!(!is_old);
        assert_eq!(info["type"], "presentation");
    }
}
