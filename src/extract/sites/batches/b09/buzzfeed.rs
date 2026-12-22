//! BuzzFeed posts (`buzzfeed.com/<user>/<slug>`): the videos a post embeds (YouTube, Facebook, Vimeo, ...), as a
//! playlist of those links. Current pages list them as `sub_buzzes` in the Next.js data, older ones in
//! `bf_bucket_data` attributes. BuzzFeed's CDN refuses a browser User-Agent from a non-browser client, so dx asks as
//! `dx/<version>`. Every post link is claimed (as yt-dlp does).

use super::common::{next_data, DX_UA};
use crate::extract::util::{host, html_unescape, jstr, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    host(url) == "buzzfeed.com" && path_parts(url).len() >= 2
}

/// Whether an embed link is a video dx can follow.
fn is_video_link(u: &str) -> bool {
    let h = host(u);
    match h.as_str() {
        "youtube.com" | "youtu.be" | "youtube-nocookie.com" | "vimeo.com" | "player.vimeo.com" | "dailymotion.com" | "tiktok.com" => true,
        "facebook.com" => u.contains("video") || u.contains("/watch"),
        _ => false,
    }
}

/// The video links of a post: Next.js `sub_buzzes`, older `bf_bucket_data`, then Facebook video iframes.
fn post_videos(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |u: String| {
        if !out.contains(&u) {
            out.push(u);
        }
    };
    if let Some(next) = next_data(html) {
        for sb in next.pointer("/props/pageProps/buzz/sub_buzzes").and_then(Value::as_array).into_iter().flatten() {
            let form = jstr(sb, &["form"]).unwrap_or_default();
            let Some(u) = jstr(sb, &["url"]).or_else(|| jstr(sb, &["original_url"])) else { continue };
            if (form == "video" || form == "embed") && is_video_link(&u) {
                add(u);
            }
        }
    }
    static BUCKET: OnceLock<Regex> = OnceLock::new();
    let bucket = BUCKET.get_or_init(|| Regex::new(r#"(?s)<div class="video-embed[^"]*"..*?rel:bf_bucket_data='([^']+)'"#).unwrap());
    for c in bucket.captures_iter(html) {
        if let Ok(bd) = serde_json::from_str::<Value>(&html_unescape(&c[1])) {
            let v = if bd["video"].is_object() { &bd["video"] } else { &bd["progload_video"] };
            if let Some(u) = jstr(v, &["url"]) {
                add(u);
            }
        }
    }
    static FB: OnceLock<Regex> = OnceLock::new();
    let fb = FB.get_or_init(|| Regex::new(r#"<iframe[^>]+src=["'](https?://(?:www\.)?facebook\.com/plugins/video\.php\?[^"']+)"#).unwrap());
    for c in fb.captures_iter(html) {
        if let Some(href) = crate::extract::util::query_param(&html_unescape(&c[1]), "href") {
            add(href);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[("User-Agent", DX_UA)]).await?;
    let id = path_parts(&page_url).last().cloned().unwrap_or_default();
    let entries: Vec<Entry> = post_videos(&html).into_iter().map(|url| Entry { url, ..Default::default() }).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("BuzzFeed: no video in this post"));
    }
    let next = next_data(&html).unwrap_or(Value::Null);
    let title = jstr(&next, &["props", "pageProps", "buzz", "title"]).or_else(|| meta(&html, &["og:title"])).unwrap_or(id.clone());
    Ok(Extracted::Playlist(Playlist {
        id,
        title: html_unescape(&title),
        extractor: "buzzfeed".into(),
        webpage_url: page_url,
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert!(matches("http://www.buzzfeed.com/abagg/this-angry-ram-destroys-a-punching-bag-like-a-boss?utm_term=4ldqpia"));
        assert!(!matches("https://www.buzzfeed.com/quizzes"));
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"buzz":{"title":"Goose","sub_buzzes":[
            {"form":"embed","url":"https://www.facebook.com/video.php?v=971793786185728"},
            {"form":"image","url":"https://img.buzzfeed.com/x.gif"},
            {"form":"embed","url":"https://twitter.com/x/status/1"},
            {"form":"video","url":"https://www.youtube.com/watch?v=aVCR29aE_OQ"}]}}}}</script>
            <div class="video-embed x" rel:bf_bucket_data='{"video":{"url":"https://www.youtube.com/watch?v=mVmBL8B-In0"}}'></div>"#;
        assert_eq!(
            post_videos(html),
            vec![
                "https://www.facebook.com/video.php?v=971793786185728",
                "https://www.youtube.com/watch?v=aVCR29aE_OQ",
                "https://www.youtube.com/watch?v=mVmBL8B-In0"
            ]
        );
    }
}
