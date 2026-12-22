//! MIT: OpenCourseWare lecture pages (`ocw.mit.edu/courses/...`), whose player is a YouTube video (handed to dx's
//! YouTube extractor; the page's MP4 download when there is no YouTube id), and MIT TechTV (`techtv.mit.edu/videos/<n>`),
//! whose player lists its files.

use super::common::{search, search_html};
use crate::extract::sites::youtube;
use crate::extract::util::{host, html_unescape, jnum, jstr, meta, path_parts, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    techtv_id(url).is_some() || is_ocw(url)
}

fn is_ocw(url: &str) -> bool {
    host(url) == "ocw.mit.edu" && path_parts(url).first().map(String::as_str) == Some("courses") && path_parts(url).len() >= 2
}

fn techtv_id(url: &str) -> Option<String> {
    if host(url) != "techtv.mit.edu" {
        return None;
    }
    let p = path_parts(url);
    if !matches!(p.first().map(String::as_str), Some("videos" | "embeds")) {
        return None;
    }
    let n: String = p.get(1)?.chars().take_while(char::is_ascii_digit).collect();
    (!n.is_empty()).then_some(n)
}

/// The YouTube link of an OCW page's player: the video.js `sources` (`video/youtube`), or the older
/// `ocw_embed_chapter_media(container, media_url, ...)` / `ocw_embed_media(...)` calls.
fn ocw_youtube(html: &str) -> Option<String> {
    if let Some(u) = search(html, &[r#""type"\s*:\s*"video/youtube"\s*,\s*"src"\s*:\s*"([^"]+)""#]) {
        return Some(u);
    }
    if let Some(u) = Regex::new(r#"(?:https?:)?//(?:www\.)?youtube(?:-nocookie)?\.com/embed/[\w-]{11}"#).unwrap().find(html) {
        return Some(u.as_str().to_string());
    }
    let call = search(html, &[r"ocw_embed_chapter_media\((.+?)\)", r"ocw_embed_media\((.+?)\)"])?;
    let args: Vec<String> = call.replace(['\'', '"'], "").split(',').map(|s| s.trim().to_string()).collect();
    args.get(1).cloned()
}

async fn ocw(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html) = http.get_text(url, &[]).await?;
    if let Some(y) = ocw_youtube(&html) {
        let y = if y.starts_with("//") { format!("https:{y}") } else { y };
        if let Some(id) = youtube::video_id(&y) {
            return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={id}") });
        }
    }
    // No YouTube player: the lecture's own download, when the page offers one.
    let dl = search(&html, &[r#"data-downloadlink\s*=\s*"([^"]+\.mp4)""#]).ok_or_else(|| ExtractError::unavailable("MIT OpenCourseWare: no video on this page"))?;
    let dl = url_join(&page, &html_unescape(&dl));
    let title = meta(&html, &["og:title", "wt.cg_s"]).or_else(|| crate::extract::util::html_title(&html)).unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: path_parts(&page).last().cloned().unwrap_or_default(),
        title,
        extractor: "ocw.mit.edu".into(),
        webpage_url: page,
        description: meta(&html, &["description", "og:description"]),
        formats: vec![Format::http("mp4", &dl, "mp4")],
        ..Default::default()
    }))
}

/// TechTV's `bitrates: [{label, url: "<ext>:<path>", width, bitrate}]` against the `ipadUrl` CloudFront base.
fn techtv_formats(raw: &str) -> Vec<Format> {
    let Some(base) = search(raw, &[r"ipadUrl: '(.+?cloudfront\.net/)"]) else { return vec![] };
    let base = if base.starts_with("//") { format!("http:{base}") } else { base };
    let Some(list) = search(raw, &[r"bitrates: (\[.+?\])"]).and_then(|j| serde_json::from_str::<Value>(&j).ok()) else { return vec![] };
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let u = jstr(f, &["url"])?;
            let (ext, path) = u.split_once(':')?;
            let mut fm = Format::http(&jstr(f, &["label"]).unwrap_or_else(|| ext.to_string()), &format!("{base}{path}"), ext);
            fm.width = jnum(f, &["width"]).map(|w| w as u32);
            fm.tbr = jnum(f, &["bitrate"]);
            Some(fm)
        })
        .collect()
}

async fn techtv(http: &Http, id: &str) -> Result<Extracted> {
    let page = format!("http://techtv.mit.edu/videos/{id}");
    let (_, raw) = http.get_text(&page, &[]).await?;
    let formats = techtv_formats(&raw);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MIT TechTV: no video files on this page"));
    }
    let clean = Regex::new(r"(?s)<!--.*?-->").unwrap().replace_all(&raw, "").into_owned();
    let title = search_html(&clean, &[r#"(?s)id="edit-title"[^>]*>(.*?)</"#]).or_else(|| meta(&raw, &["og:title"])).unwrap_or_else(|| id.to_string());
    let description = search_html(&clean, &[r#"(?s)id="edit-description"[^>]*>(.*?)</div>"#]).map(|d| Regex::new(r"<[^>]+>").unwrap().replace_all(&d, "").trim().to_string());
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "techtv.mit.edu".into(),
        webpage_url: page,
        description,
        thumbnail: search(&raw, &[r"(?s)playlist:.*?url: '(.+?)'"]),
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = techtv_id(url) {
        return techtv(http, &id).await;
    }
    ocw(http, url).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_players() {
        assert!(matches("http://ocw.mit.edu/courses/electrical-engineering-and-computer-science/6-041-probabilistic-systems-analysis-and-applied-probability-fall-2010/video-lectures/lecture-7-multiple-variables-expectations-independence/"));
        assert!(!matches("https://ocw.mit.edu/search/"));
        assert_eq!(techtv_id("http://techtv.mit.edu/videos/25418-mit-dna-learning-center-set").as_deref(), Some("25418"));
        assert_eq!(techtv_id("http://techtv.mit.edu/embeds/25418").as_deref(), Some("25418"));
        let h = r#"data-setup='{ "sources": [{"type": "video/youtube", "src": "https://www.youtube.com/embed/EObHWIEKGjA"}] }'"#;
        assert_eq!(ocw_youtube(h).as_deref(), Some("https://www.youtube.com/embed/EObHWIEKGjA"));
        let old = r#"ocw_embed_chapter_media('embed1', 'https://www.youtube.com/v/7K1sB05pE0A', 'youtube', '/x', 'img.jpg', 0, 0, 'cap.srt')"#;
        assert_eq!(ocw_youtube(old).as_deref(), Some("https://www.youtube.com/v/7K1sB05pE0A"));
        let raw = r#"ipadUrl: '//d1baxxa0joomi3.cloudfront.net/abc/x.mp4', bitrates: [{"label":"720p","url":"mp4:abc/720.mp4","width":1280,"bitrate":2000}]"#;
        let f = techtv_formats(raw);
        assert_eq!((f[0].format_id.as_str(), f[0].url.as_str(), f[0].width), ("720p", "http://d1baxxa0joomi3.cloudfront.net/abc/720.mp4", Some(1280)));
    }
}
