//! Hytale news posts (`hytale.com/news/<year>/<month>/<slug>`): the post's clips as a playlist, older posts' Cloudflare
//! Stream clips (handed to dx's Cloudflare Stream extractor, titled from the site's media page when it lists them)
//! and newer posts' YouTube embeds.

use super::common::re;
use crate::extract::util::{html_title, html_unescape, json_after, meta, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use std::collections::HashMap;
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?hytale\.com/news/\d+/\d+/([a-z0-9-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The post's clips in page order: Cloudflare Stream ids (32 hex) and, on newer posts, YouTube embed ids (11 chars).
fn clip_hashes(html: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let mut seen = std::collections::HashSet::new();
    re(&RE, r#"<stream\s+class\s*=\s*"ql-video\s+cf-stream"\s+src\s*=\s*"([a-f0-9]{32})"|youtube(?:-nocookie)?\.com/embed/([A-Za-z0-9_-]{11})"#)
        .captures_iter(html)
        .filter_map(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()))
        .filter(|h| seen.insert(h.clone()))
        .collect()
}

fn clip_url(id: &str) -> String {
    if id.len() == 32 {
        smuggle_referer(&format!("https://cloudflarestream.com/{id}/manifest/video.mpd?parentOrigin=https%3A%2F%2Fhytale.com"), "https://hytale.com/")
    } else {
        format!("https://www.youtube.com/watch?v={id}")
    }
}

/// Clip captions by Stream id, from the media page's `window.__INITIAL_COMPONENTS_STATE__`.
fn clip_titles(media_page: &str) -> HashMap<String, String> {
    let Some(state) = json_after(media_page, "window.__INITIAL_COMPONENTS_STATE__ =").or_else(|| json_after(media_page, "window.__INITIAL_COMPONENTS_STATE__=")) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    let mut clips = Vec::new();
    crate::extract::util::find_values(&state, "clips", &mut clips);
    for c in clips.iter().filter_map(|c| c.as_array()).flatten() {
        if let (Some(src), Some(cap)) = (c["src"].as_str(), c["caption"].as_str()) {
            out.insert(src.to_string(), cap.to_string());
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Hytale: no such news post"),
        _ => e,
    })?;
    let hashes = clip_hashes(&html);
    if hashes.is_empty() {
        return Err(ExtractError::unavailable("Hytale: this news post has no video"));
    }
    let titles = match http.get_text("https://hytale.com/media", &[]).await {
        Ok((_, m)) => clip_titles(&m),
        Err(_) => HashMap::new(),
    };
    let entries = hashes
        .into_iter()
        .map(|h| Entry {
            url: clip_url(&h),
            title: titles.get(&h).cloned(),
            id: Some(h),
            ..Default::default()
        })
        .collect();
    let title = meta(&html, &["og:title"])
        .or_else(|| html_title(&html).map(|t| t.trim_end_matches(" | Hytale").to_string()))
        .map(|t| html_unescape(&t))
        .unwrap_or_else(|| id.clone());
    Ok(Extracted::Playlist(Playlist { id, title, extractor: "Hytale".into(), webpage_url: url.to_string(), uploader: None, entries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(slug("https://hytale.com/news/2021/07/summer-2021-development-update").as_deref(), Some("summer-2021-development-update"));
        assert_eq!(slug("https://www.hytale.com/news/2019/11/hytale-graphics-update").as_deref(), Some("hytale-graphics-update"));
        assert!(slug("https://hytale.com/news").is_none());
        let h = r#"<stream class="ql-video cf-stream" src="e81c485b3973932443366d4c5f90ca55" controls=""><stream class="ql-video cf-stream" src="2ac68072b54da65dad6917315b0f9757">"#;
        assert_eq!(clip_hashes(h), vec!["e81c485b3973932443366d4c5f90ca55", "2ac68072b54da65dad6917315b0f9757"]);
        let y = r#"<iframe src="https://www.youtube.com/embed/e9j8DqVHcoU?rel=0"></iframe><iframe src="https://www.youtube.com/embed/e9j8DqVHcoU">"#;
        assert_eq!(clip_hashes(y), vec!["e9j8DqVHcoU"]);
        assert_eq!(clip_url("e9j8DqVHcoU"), "https://www.youtube.com/watch?v=e9j8DqVHcoU");
        let m = r#"<script>window.__INITIAL_COMPONENTS_STATE__ = [{"media": {"clips": [{"src": "ed51", "caption": "Avatar Personalization"}]}}];</script>"#;
        assert_eq!(clip_titles(m).get("ed51").map(String::as_str), Some("Avatar Personalization"));
        assert!(crate::extract::sites::cloudflarestream::matches(&format!(
            "https://cloudflarestream.com/{}/manifest/video.mpd?parentOrigin=https%3A%2F%2Fhytale.com",
            "e81c485b3973932443366d4c5f90ca55"
        )));
    }
}
