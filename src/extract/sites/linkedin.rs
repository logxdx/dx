//! LinkedIn public posts (`linkedin.com/posts/<user>_<slug>-activity-<id>-<code>`,
//! `linkedin.com/feed/update/urn:li:activity:<id>`): the public page's `<video data-sources="[...]">` lists the MP4
//! renditions, as in yt-dlp's LinkedInIE. A post shown only to members redirects to the sign-in page.

use crate::extract::util::{host, html_unescape, json_at, json_ld, jstr, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    post_id(url).is_some()
}

fn post_id(url: &str) -> Option<String> {
    if host(url) != "linkedin.com" {
        return None;
    }
    let p = path_parts(url);
    let digits = |s: &str| s.len() >= 15 && s.bytes().all(|b| b.is_ascii_digit());
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["posts", slug, ..] => {
            // `<user>_<words>-activity-<id>-<4 chars>` (or `-ugcPost-<id>-`).
            let parts: Vec<&str> = slug.rsplit('-').collect();
            parts.get(1).filter(|s| digits(s)).map(|s| s.to_string())
        }
        ["feed", "update", urn, ..] => urn.rsplit(':').next().filter(|s| digits(s)).map(str::to_string),
        _ => None,
    }
}

/// An attribute of an HTML tag, unescaped.
fn attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?s)\s{}\s*=\s*"([^"]*)""#, regex::escape(name))).ok()?;
    re.captures(tag).map(|c| html_unescape(&c[1]))
}

/// The video of a post: from the `<video data-sources>` tag, or from the player's JSON (`"playlist":[{"sources":
/// [...]}]`), which LinkedIn serves instead to a client that takes compressed pages. Returns (formats, captions URL,
/// poster URL, duration).
fn parse_video(html: &str) -> Option<(Vec<Format>, Option<String>, Option<String>, Option<f64>)> {
    if let Some(tag) = Regex::new(r"(?s)<video[^>]+data-sources=[^>]+>").ok()?.find(html) {
        let tag = tag.as_str();
        let sources: Value = serde_json::from_str(&attr(tag, "data-sources")?).ok()?;
        let formats = formats_of(&sources)?;
        return Some((formats, attr(tag, "data-captions-url").filter(|u| u.starts_with("http")), attr(tag, "data-poster-url"), None));
    }
    let at = html.find(r#""playlist":[{"sourceType""#)?;
    let list = json_at(html, at + r#""playlist":"#.len())?;
    let v = list.get(0)?;
    let formats = formats_of(&v["sources"])?;
    let captions = v["textTracks"].as_array().into_iter().flatten().find_map(|t| jstr(t, &["src"]));
    Some((formats, captions, None, v["duration"].as_f64()))
}

fn formats_of(sources: &Value) -> Option<Vec<Format>> {
    let formats: Vec<Format> = sources
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let u = jstr(s, &["src"])?;
            let mime = jstr(s, &["type"]).unwrap_or_default();
            if mime.contains("mpegurl") || mime.contains("mpegURL") {
                return Some(Format::hls("hls", &u));
            }
            let ext = crate::extract::util::mime_ext(&mime).map(str::to_string).unwrap_or_else(|| "mp4".into());
            // The path names the rendition: `.../mp4-720p-30fp-crf28/...`.
            let height = Regex::new(r"mp4-(\d+)p").ok()?.captures(&u).and_then(|c| c[1].parse().ok());
            let mut f = Format::http(&height.map(|h: u32| format!("mp4-{h}p")).unwrap_or_else(|| format!("mp4-{i}")), &u, &ext);
            f.height = height;
            f.tbr = s["data-bitrate"].as_f64().map(|b| b / 1000.0);
            Some(f)
        })
        .collect();
    Some(formats)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/login") || final_url.contains("/authwall") || final_url.contains("/signup") {
        return Err(ExtractError::login("LinkedIn shows this post only to signed-in members"));
    }
    let (formats, captions, poster, duration) = parse_video(&html).ok_or_else(|| ExtractError::unavailable("this LinkedIn post has no video"))?;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("this LinkedIn post has no video"));
    }
    let uploader = json_ld(&html)
        .iter()
        .find(|v| v["@type"] == "SocialMediaPosting" || v["@type"] == "VideoObject")
        .and_then(|v| jstr(v, &["author", "name"]).or_else(|| jstr(v, &["creator", "name"])));
    let likes = Regex::new(r#"data-num-reactions="(\d+)""#).ok().and_then(|r| r.captures(&html)).and_then(|c| c[1].parse().ok());
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(c) = captions {
        subtitles.insert("en".to_string(), vec![Subtitle { url: c, ext: "vtt".into(), name: None }]);
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title", "twitter:title"]).or_else(|| crate::extract::util::html_title(&html)).unwrap_or_else(|| id.clone()),
        extractor: "linkedin".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        description: meta(&html, &["og:description", "description"]),
        uploader,
        duration,
        like_count: likes,
        thumbnail: poster.or_else(|| meta(&html, &["og:image"])),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_and_video() {
        assert_eq!(
            super::post_id("https://www.linkedin.com/posts/the-mathworks_2_what-is-mathworks-cloud-center-activity-7151241570371948544-4Gu7").as_deref(),
            Some("7151241570371948544")
        );
        assert_eq!(
            super::post_id("https://www.linkedin.com/feed/update/urn:li:activity:7016901149999955968/?utm_source=share").as_deref(),
            Some("7016901149999955968")
        );
        assert_eq!(super::post_id("https://www.linkedin.com/in/someone"), None);
        let html = r#"<video class="x" data-sources="[{&quot;src&quot;:&quot;https://dms.licdn.com/playlist/vid/v2/X/mp4-720p-30fp-crf28/0/1?e=1&amp;t=a&quot;,&quot;type&quot;:&quot;video/mp4&quot;,&quot;data-bitrate&quot;:125498}]" data-poster-url="https://media.licdn.com/p.jpg"></video>"#;
        let (f, c, p, _) = super::parse_video(html).unwrap();
        assert_eq!((f[0].height, f[0].url.as_str()), (Some(720), "https://dms.licdn.com/playlist/vid/v2/X/mp4-720p-30fp-crf28/0/1?e=1&t=a"));
        assert_eq!((c, p.as_deref()), (None, Some("https://media.licdn.com/p.jpg")));
        // The player-JSON form of the page.
        let html = r#"<script>{"x":1,"playlist":[{"sourceType":"MI_MANAGED","sources":[{"src":"https://dms.licdn.com/h?e=1&t=a","type":"application/x-mpegURL"},{"src":"https://dms.licdn.com/playlist/vid/v2/X/mp4-360p-30fp-crf28/0/1?e=1","type":"video/mp4"}],"duration":161.894,"textTracks":[{"src":"https://dms.licdn.com/c.vtt","kind":"captions"}]}]}</script>"#;
        let (f, c, _, d) = super::parse_video(html).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].protocol, f[1].height), (crate::extract::Protocol::M3u8, Some(360)));
        assert_eq!((c.as_deref(), d), (Some("https://dms.licdn.com/c.vtt"), Some(161.894)));
    }
}
