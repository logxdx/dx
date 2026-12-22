//! Tenor GIFs and stickers (`tenor.com/view/<slug>-<id>`, `tenor.com/<lang>/view/...`): the page's store cache lists
//! every rendition (`media_formats`: MP4, WebM, GIF, ...); the MP4 is the default.

use crate::extract::util::{date_from_unix, find_objects_with, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    post_id(url).is_some()
}

fn post_id(url: &str) -> Option<String> {
    if host(url) != "tenor.com" {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "view")?;
    let slug = p.get(i + 1)?;
    let id = slug.rsplit('-').next()?;
    (id.len() >= 4 && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

/// The post's entry in the page's store cache.
fn find_post(html: &str, id: &str) -> Option<Value> {
    let re = Regex::new(r#"(?s)<script id="store-cache"[^>]*>(.*?)</script>"#).ok()?;
    let cache: Value = serde_json::from_str(re.captures(html)?.get(1)?.as_str()).ok()?;
    for kind in ["gifs", "stickers"] {
        if let Some(r) = cache.pointer(&format!("/{kind}/byId/g:{id}/results/0")) {
            return Some(r.clone());
        }
    }
    let mut found = Vec::new();
    find_objects_with(&cache, "media_formats", &mut found);
    found.into_iter().find(|o| jstr(o, &["legacy_info", "post_id"]).as_deref() == Some(id)).cloned()
}

fn formats_of(post: &Value) -> Vec<Format> {
    let has_audio = post["hasaudio"].as_bool() == Some(true);
    let mut out = Vec::new();
    for (key, ext, pref) in [
        ("mp4", "mp4", 0),
        ("webm", "webm", -1),
        ("loopedmp4", "mp4", -2),
        ("tinymp4", "mp4", -3),
        ("nanomp4", "mp4", -4),
        ("gif", "gif", -10),
        ("mediumgif", "gif", -11),
        ("tinygif", "gif", -12),
    ] {
        let m = &post["media_formats"][key];
        let Some(u) = jstr(m, &["url"]) else { continue };
        let mut f = Format::http(key, &u, ext);
        f.width = m["dims"][0].as_u64().map(|x| x as u32);
        f.height = m["dims"][1].as_u64().map(|x| x as u32);
        f.filesize = jnum(m, &["size"]).map(|x| x as u64);
        f.preference = Some(pref);
        if ext == "gif" {
            f.vcodec = Some("gif".into());
        }
        if !has_audio || ext == "gif" {
            f.acodec = Some("none".into());
        }
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let post = find_post(&html, &id).ok_or_else(|| ExtractError::parse("Tenor: no post data on the page"))?;
    let formats = formats_of(&post);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Tenor: this post has no video rendition"));
    }
    let ts = jnum(&post, &["created"]).map(|t| t as i64);
    let title = jstr(&post, &["h1_title"])
        .or_else(|| jstr(&post, &["title"]).filter(|t| !t.is_empty()))
        .or_else(|| jstr(&post, &["content_description"]))
        .unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "tenor".into(),
        webpage_url: jstr(&post, &["itemurl"]).unwrap_or(page_url),
        description: jstr(&post, &["content_description"]),
        uploader: jstr(&post, &["user", "username"]).filter(|s| !s.is_empty()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&post["media_formats"]["mp4"], &["duration"]),
        thumbnail: jstr(&post["media_formats"]["gifpreview"], &["url"]),
        tags: post["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_and_cache() {
        assert_eq!(super::post_id("https://tenor.com/view/cat-gif-25037779").as_deref(), Some("25037779"));
        assert_eq!(super::post_id("https://tenor.com/de/view/pacoleon-gif-25037779").as_deref(), Some("25037779"));
        assert_eq!(super::post_id("https://tenor.com/search/cat-gifs"), None);
        let html = r#"<script id="store-cache" type="text/x-cache">{"gifs":{"byId":{"g:42":{"results":[{"legacy_info":{"post_id":"42"},"hasaudio":false,"media_formats":{"mp4":{"url":"https://media.tenor.com/a/x.mp4","dims":[10,20],"size":5},"gif":{"url":"https://media.tenor.com/b/x.gif","dims":[10,20]}}}]}}}}</script>"#;
        let post = super::find_post(html, "42").unwrap();
        let f = super::formats_of(&post);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].acodec.as_deref()), ("mp4", Some(20), Some("none")));
    }
}
