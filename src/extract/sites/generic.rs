//! Any other page: a direct media link, or an HTML page whose video can be found in its meta tags, `<video>` tags,
//! JSON-LD, an embedded player of a known site, or a stream URL written somewhere in the page.

use crate::extract::util::{self, html_title, json_ld, jstr, meta, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Protocol, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

const MEDIA_EXTS: &[&str] = &["mp4", "m4v", "webm", "mkv", "mov", "flv", "ogv", "mp3", "m4a", "aac", "ogg", "opus", "flac", "wav", "ts"];

fn protocol_of(url: &str, mime: Option<&str>) -> Option<Protocol> {
    let ext = url_ext(url);
    let mime = mime.unwrap_or("");
    if ext.as_deref() == Some("m3u8") || mime.contains("mpegurl") {
        return Some(Protocol::M3u8);
    }
    if ext.as_deref() == Some("mpd") || mime.contains("dash+xml") {
        return Some(Protocol::Dash);
    }
    if mime.starts_with("video/") || mime.starts_with("audio/") || ext.as_deref().is_some_and(|e| MEDIA_EXTS.contains(&e)) {
        return Some(Protocol::Https);
    }
    None
}

fn format_for(url: &str, mime: Option<&str>, id: String) -> Option<Format> {
    let protocol = protocol_of(url, mime)?;
    let ext = match protocol {
        Protocol::M3u8 | Protocol::Dash => "mp4".to_string(),
        Protocol::Https => url_ext(url)
            .filter(|e| MEDIA_EXTS.contains(&e.as_str()))
            .or_else(|| mime.and_then(util::mime_ext).map(str::to_string))
            .unwrap_or_else(|| "mp4".into()),
    };
    let audio_only = matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "ogg" | "opus" | "flac" | "wav")
        || mime.is_some_and(|m| m.starts_with("audio/"));
    let (mut vcodec, acodec) = mime.map(util::codecs_from_mime).unwrap_or((None, None));
    if audio_only {
        vcodec = Some("none".into());
    }
    Some(Format { format_id: id, url: url.to_string(), ext, protocol, vcodec, acodec, ..Default::default() })
}

/// An iframe or link to a site with its own extractor.
fn known_embed(url: &str) -> bool {
    let h = util::host(url);
    super::youtube::matches(url) && super::youtube::video_id(url).is_some()
        || h.ends_with("vimeo.com")
        || h.ends_with("dailymotion.com")
        || h == "dai.ly"
        || h.ends_with("streamable.com")
        || h.ends_with("twitch.tv")
        || h == "x.com"
        || h == "twitter.com"
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ExtractError::unsupported(url));
    }
    // A direct media link needs no page: its type is known from the extension or the server's Content-Type.
    let (final_url, ctype, size) = http.probe(url, &[]).await?;
    if let Some(mut f) = format_for(&final_url, ctype.as_deref(), "direct".into()) {
        f.filesize = size.filter(|_| f.protocol == Protocol::Https);
        let name = final_url.rsplit('/').next().unwrap_or("media").split('?').next().unwrap_or("media").to_string();
        let title = name.rsplit_once('.').map(|(t, _)| t.to_string()).unwrap_or(name.clone());
        let title = percent_decode(&title);
        return Ok(Extracted::Video(Media {
            id: title.clone(),
            title,
            extractor: "generic".into(),
            webpage_url: url.to_string(),
            formats: vec![f],
            ..Default::default()
        }));
    }
    if !ctype.as_deref().unwrap_or("text/html").contains("html") {
        return Err(ExtractError::unsupported(url));
    }
    let (page_url, html) = http.get_text(&final_url, &[]).await?;
    from_html(&page_url, &html)
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_string())
}

/// Finds the media in an HTML page (separate from the fetch so it can be tested offline).
pub fn from_html(page_url: &str, html: &str) -> Result<Extracted> {
    let mut found: Vec<(String, Option<String>)> = Vec::new();
    let mut push = |u: String, mime: Option<String>| {
        let u = u.replace("\\/", "/").replace("\\u0026", "&").replace("&amp;", "&");
        found.push((url_join(page_url, &u), mime));
    };

    for key in ["og:video:secure_url", "og:video:url", "og:video", "twitter:player:stream", "contenturl"] {
        if let Some(v) = meta(html, &[key]) {
            let mime = meta(html, &["og:video:type", "twitter:player:stream:content_type"]);
            push(v, mime);
        }
    }
    static VIDEO: OnceLock<Regex> = OnceLock::new();
    static SRC: OnceLock<Regex> = OnceLock::new();
    static TYPE: OnceLock<Regex> = OnceLock::new();
    let video_re = VIDEO.get_or_init(|| Regex::new(r#"(?is)<(?:video|audio|source)\b[^>]*>"#).unwrap());
    let src_re = SRC.get_or_init(|| Regex::new(r#"(?is)\b(?:data-)?src\s*=\s*["']([^"']+)["']"#).unwrap());
    let type_re = TYPE.get_or_init(|| Regex::new(r#"(?is)\btype\s*=\s*["']([^"']+)["']"#).unwrap());
    for tag in video_re.find_iter(html) {
        if let Some(src) = src_re.captures(tag.as_str()) {
            let mime = type_re.captures(tag.as_str()).map(|c| c[1].to_string());
            if !src[1].starts_with("blob:") {
                push(src[1].to_string(), mime);
            }
        }
    }
    let ld = json_ld(html);
    let mut ld_video: Option<Value> = None;
    for item in &ld {
        let t = item.get("@type").map(|t| t.to_string()).unwrap_or_default();
        if t.contains("VideoObject") || t.contains("AudioObject") {
            if let Some(c) = jstr(item, &["contentUrl"]) {
                push(c, jstr(item, &["encodingFormat"]));
            }
            if ld_video.is_none() {
                ld_video = Some(item.clone());
            }
        }
    }
    // Stream and media URLs written anywhere in the page (player configs, JSON blobs).
    static RAW: OnceLock<Regex> = OnceLock::new();
    let raw_re = RAW.get_or_init(|| {
        // Backslashes allowed inside: JSON writes `https:\/\/cdn\/a.m3u8`, unescaped by `push`.
        Regex::new(r#"https?:(?:\\?/){2}[^\s"'<>]+?\.(?:m3u8|mpd|mp4|webm|m4a|mp3)(?:\?[^\s"'<>\\]*)?(?:["'\s<>\\]|$)"#).unwrap()
    });
    for m in raw_re.find_iter(html) {
        let s = m.as_str().trim_end_matches(['"', '\'', ' ', '<', '>', '\\', '\n', '\t']);
        push(s.to_string(), None);
    }

    let mut formats = Vec::new();
    let mut seen = HashSet::new();
    for (u, mime) in found {
        if !seen.insert(u.clone()) {
            continue;
        }
        if known_embed(&u) {
            continue;
        }
        let id = format!("{}-{}", formats.len(), url_ext(&u).unwrap_or_else(|| "media".into()));
        if let Some(mut f) = format_for(&u, mime.as_deref(), id) {
            f.http_headers.insert("Referer".into(), page_url.to_string());
            // Streams are usually the full ladder; plain files found loose in a page are often previews.
            f.preference = Some(match f.protocol {
                Protocol::M3u8 | Protocol::Dash => 1,
                Protocol::Https => 0,
            });
            formats.push(f);
        }
    }

    if formats.is_empty() {
        // An embedded player of a site dx knows: extract that instead.
        static IFRAME: OnceLock<Regex> = OnceLock::new();
        let iframe_re = IFRAME.get_or_init(|| Regex::new(r#"(?is)<iframe\b[^>]*\bsrc\s*=\s*["']([^"']+)["']"#).unwrap());
        let embed = iframe_re
            .captures_iter(html)
            .map(|c| url_join(page_url, &c[1]))
            .chain(ld_video.as_ref().and_then(|v| jstr(v, &["embedUrl"])))
            .chain(meta(html, &["og:video:url", "og:video", "twitter:player"]))
            .find(|u| known_embed(u));
        if let Some(e) = embed {
            return Ok(Extracted::Url { url: e });
        }
        return Err(ExtractError::unsupported(page_url));
    }

    let title = meta(html, &["og:title", "twitter:title"])
        .or_else(|| ld_video.as_ref().and_then(|v| jstr(v, &["name"])))
        .or_else(|| html_title(html))
        .unwrap_or_else(|| "video".into());
    let thumb = meta(html, &["og:image", "twitter:image"]).map(|t| url_join(page_url, &t));
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), page_url.to_string());
    let id = page_url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("video")
        .split(['?', '#'])
        .next()
        .unwrap_or("video")
        .to_string();
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "generic".into(),
        webpage_url: page_url.to_string(),
        description: meta(html, &["og:description", "description"]),
        duration: ld_video.as_ref().and_then(|v| jstr(v, &["duration"])).and_then(|d| util::parse_duration(&d)),
        upload_date: ld_video.as_ref().and_then(|v| jstr(v, &["uploadDate"])).and_then(|d| util::date_from_iso(&d)),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        uploader: ld_video.as_ref().and_then(|v| jstr(v, &["author", "name"])),
        formats,
        http_headers: headers,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_video_in_a_page() {
        let html = r#"<html><head><meta property="og:title" content="Clip"><meta property="og:video" content="/v/clip.mp4">
            <script>var cfg = {"hls":"https:\/\/cdn.example\/live\/master.m3u8?t=1"};</script></head>
            <body><video src="blob:xyz"></video><source src="clip-720.webm" type="video/webm"></body></html>"#;
        let Extracted::Video(m) = from_html("https://example.org/watch/42", html).unwrap() else { panic!() };
        assert_eq!(m.title, "Clip");
        assert_eq!(m.id, "42");
        let urls: Vec<_> = m.formats.iter().map(|f| (f.url.as_str(), f.protocol)).collect();
        assert!(urls.contains(&("https://example.org/v/clip.mp4", Protocol::Https)));
        assert!(urls.contains(&("https://example.org/watch/clip-720.webm", Protocol::Https)));
        assert!(urls.contains(&("https://cdn.example/live/master.m3u8?t=1", Protocol::M3u8)));
    }

    #[test]
    fn hands_embeds_to_their_extractor() {
        let html = r#"<iframe src="https://www.youtube.com/embed/dQw4w9WgXcQ?rel=0"></iframe>"#;
        match from_html("https://blog.example/post", html).unwrap() {
            Extracted::Url { url } => assert!(url.contains("dQw4w9WgXcQ")),
            other => panic!("{other:?}"),
        }
        assert!(from_html("https://blog.example/post", "<p>no video</p>").is_err());
    }
}
