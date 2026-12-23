//! UDN video (聯合影音, `video.udn.com/embed/news/<n>`, `/play/news/<n>`, and the `/news/<n>` watch page): the player
//! options name one API link per kind (HLS, MP4, HDS), each answering with the signed media link. A YouTube video is
//! handed to the YouTube extractor. HDS (Flash) is left out.

use super::common::{cap, js_to_json, search};
use crate::extract::util::{abs_url, html_unescape, jstr, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://video\.udn\.com/(?:(?:embed|play)/)?news/(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The `video: {...}` object of the player options (kind to API link).
fn video_urls(page: &str) -> Option<Value> {
    let block = search(page, &[r#"(?s)var\s+options\s*=\s*\{.*?video\s*:\s*(\{[^}]*\})"#])?;
    serde_json::from_str(&js_to_json(&block)).ok()
}

/// Height and bitrate from an MP4 name like `..._720p_2628.mp4`.
fn height_tbr(u: &str) -> (Option<u32>, Option<f64>) {
    let re = crate::extract::util::regex_cached(r"_(\d+)p_(\d+)\.mp4").unwrap();
    match re.captures(u) {
        Some(c) => (c[1].parse().ok(), c[2].parse().ok()),
        None => (None, None),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let embed = format!("https://video.udn.com/embed/news/{id}");
    let (_, page) = http.get_text(&embed, &[]).await?;
    let videos = video_urls(&page).ok_or_else(|| ExtractError::unavailable(format!("UDN: no video in news {id}")))?;
    if let Some(yt) = jstr(&videos, &["youtube"]).filter(|u| !u.is_empty()) {
        return Ok(Extracted::Url { url: abs_url(&yt) });
    }
    let title = search(&page, &[r#"(?s)var\s+options\s*=.*?\btitle\s*:\s*'(.+?)'\s*,"#]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.clone());
    let poster = search(&page, &[r#"(?s)var\s+options\s*=.*?\bposter\s*:\s*'(.+?)'\s*,"#]).map(|p| abs_url(&p));
    let duration = search(&page, &[r#"(?s)var\s+options\s*=.*?\bduration\s*:\s*'(\d+)'"#]).and_then(|d| d.parse().ok());
    let mut formats = Vec::new();
    for (kind, api) in videos.as_object().into_iter().flatten() {
        let Some(api) = api.as_str().filter(|a| !a.is_empty()) else { continue };
        let (_, link) = match http.get_text(&url_join(&embed, api), &[("Referer", &embed)]).await {
            Ok(r) => r,
            Err(_) => continue,
        };
        let link = link.trim().to_string();
        if !link.starts_with("http") {
            continue;
        }
        match url_ext(&link).as_deref() {
            Some("m3u8") => formats.push(Format::hls("hls", &link)),
            Some("f4m") => {}
            _ => {
                let mut f = Format::http(&format!("http-{kind}"), &link, "mp4");
                (f.height, f.tbr) = height_tbr(&link);
                formats.push(f);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("UDN: news {id} gave no playable link")));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "UDNEmbed".into(),
        webpage_url: format!("https://video.udn.com/news/{id}"),
        thumbnail: poster,
        duration,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_options() {
        assert_eq!(video_id("http://video.udn.com/embed/news/300040").as_deref(), Some("300040"));
        assert_eq!(video_id("https://video.udn.com/play/news/303776").as_deref(), Some("303776"));
        assert_eq!(video_id("https://video.udn.com/news/1308561").as_deref(), Some("1308561"));
        assert!(video_id("https://udn.com/news/story/7266/1").is_none());
        let page = "var options = {\n renderer: (!query.renderer ? 1 : 2),\n title: 'T',\n video: {\n hls: '//video.udn.com/a/hls/H/cdn',\n mp4: '//video.udn.com/a/mp4/H/cdn'\n },\n duration: '131'\n};";
        let v = video_urls(page).unwrap();
        assert_eq!(jstr(&v, &["mp4"]).as_deref(), Some("//video.udn.com/a/mp4/H/cdn"));
        assert_eq!(height_tbr("https://cdn.udn.com/media/video/1_720p_2628.mp4?E=1"), (Some(720), Some(2628.0)));
    }
}
