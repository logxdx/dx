//! Pear Video (`pearvideo.com/video_<id>`): the page's `<quality>Url = "..."` script variables list the MP4 files;
//! newer pages leave them out and the `videoStatus.jsp` endpoint answers them instead (its `srcUrl` carries a
//! timestamp in place of the `cont-<id>` part of the real link).

use super::common::{re, search, search_html};
use crate::extract::util::{date_from_unix, jstr, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?pearvideo\.com/video_(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

const QUALITIES: [&str; 7] = ["ldflv", "ld", "sdflv", "sd", "hdflv", "hd", "src"];

fn quality(id: &str) -> i32 {
    QUALITIES.iter().position(|q| *q == id).map(|i| i as i32).unwrap_or(-1)
}

/// The `<id>Url = "<link>"` variables of the page.
fn page_formats(html: &str) -> Vec<Format> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"([a-zA-Z]+)Url\s*=\s*(?:"((?:https?:)?//[^"]+?)"|'((?:https?:)?//[^']+?)')"#)
        .captures_iter(html)
        .map(|c| {
            let u = crate::extract::util::abs_url(c.get(2).or(c.get(3)).unwrap().as_str());
            let mut f = Format::http(&c[1], &u, &crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into()));
            f.preference = Some(quality(&c[1]));
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let mut formats = page_formats(&html);
    if formats.is_empty() {
        let api = format!("https://www.pearvideo.com/videoStatus.jsp?contId={id}");
        let info = http.get_json(&api, &[("Referer", &page)]).await?;
        let sys = jstr(&info, &["systemTime"]).unwrap_or_default();
        for (k, v) in info["videoInfo"]["videos"].as_object().into_iter().flatten() {
            let Some(v) = v.as_str().filter(|v| v.starts_with("http")) else { continue };
            let u = if k == "srcUrl" && !sys.is_empty() { v.replace(&sys, &format!("cont-{id}")) } else { v.to_string() };
            let qid = k.trim_end_matches("Url");
            let mut f = Format::http(k, &u, &crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into()));
            f.preference = Some(quality(qid));
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Pear Video: no video files on this page"));
    }
    let title = search_html(&html, &[r#"<h1[^>]+\bclass=["']video-tt["'][^>]*>([^<]+)"#, r#"<[^>]+\bdata-title="([^"]+)""#])
        .unwrap_or_else(|| id.clone());
    let description = search_html(&html, &[r#"<div[^>]+\bclass=["']summary["'][^>]*>([^<]+)"#, r#"<[^>]+\bdata-summary="([^"]+)""#])
        .or_else(|| meta(&html, &["description"]));
    let ts = search(&html, &[r#"<div[^>]+\bclass=["']date["'][^>]*>([^<]+)"#]).and_then(|d| unix_from_iso(d.trim()));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "pearvideo".into(),
        webpage_url: page,
        description,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_vars() {
        assert_eq!(video_id("http://www.pearvideo.com/video_1076290").as_deref(), Some("1076290"));
        assert!(!matches("https://www.pearvideo.com/category_1"));
        let html = r#"var contId="1076290",srcUrl="https://video.pearvideo.com/mp4/a.mp4",hdUrl="",sdUrl='//video.pearvideo.com/mp4/b-sd.mp4';"#;
        let f = page_formats(html);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].preference), ("src", Some(6)));
        assert_eq!(f[1].url, "https://video.pearvideo.com/mp4/b-sd.mp4");
        assert_eq!(unix_from_iso("2017-05-08 16:28"), Some(1494260880));
    }
}
