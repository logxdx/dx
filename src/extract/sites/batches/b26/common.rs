//! Helpers shared by this batch's sites: regex lookups, a format from a stream link by its kind, Next.js page data,
//! and picking one item of a page that holds several (`#dx-item=<id>` in the link).

use crate::extract::util::{html_unescape, json_after, url_ext};
use crate::extract::{Format, Media};
use serde_json::Value;

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| crate::extract::util::regex_cached(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Like [`search`], HTML entities decoded and trimmed.
pub fn search_html(text: &str, pats: &[&str]) -> Option<String> {
    search(text, pats).map(|s| html_unescape(s.trim())).filter(|s| !s.is_empty())
}

/// The named groups of `pat` against `text` (yt-dlp's `_match_valid_url`): None when it doesn't match.
pub fn captures(pat: &str, text: &str) -> Option<Vec<Option<String>>> {
    let re = crate::extract::util::regex_cached(pat).ok()?;
    let c = re.captures(text)?;
    Some((0..c.len()).map(|i| c.get(i).map(|m| m.as_str().to_string())).collect())
}

/// A format for a stream link by its kind: an HLS or DASH manifest (expanded by the engine) or a plain file.
pub fn stream_format(id: &str, url: &str) -> Format {
    let ext = url_ext(url).unwrap_or_default();
    if ext == "m3u8" || url.contains(".m3u8") {
        Format::hls(id, url)
    } else if ext == "mpd" || url.contains(".mpd") {
        Format::dash(id, url)
    } else if ext == "mp3" || ext == "m4a" || ext == "aac" {
        Format::http(id, url, &ext).audio_only(if ext == "mp3" { "mp3" } else { "aac" })
    } else {
        Format::http(id, url, if ext.is_empty() || ext.len() > 4 { "mp4" } else { &ext })
    }
}

/// A video with the given id, title, extractor name, page and formats (the rest left empty).
pub fn media(id: &str, title: &str, extractor: &str, webpage_url: &str, formats: Vec<Format>) -> Media {
    Media {
        id: id.into(),
        title: title.into(),
        extractor: extractor.into(),
        webpage_url: webpage_url.into(),
        formats,
        ..Default::default()
    }
}

/// The `__NEXT_DATA__` JSON of a Next.js page.
pub fn next_data(html: &str) -> Option<Value> {
    let start = html.find("id=\"__NEXT_DATA__\"")?;
    json_after(&html[start..], ">")
}

/// The `og:title` (else `<title>`) of a page.
pub fn og_title(html: &str) -> Option<String> {
    crate::extract::util::meta(html, &["og:title", "twitter:title"]).or_else(|| crate::extract::util::html_title(html))
}

/// URL-safe base64 with padding (Python's `base64.urlsafe_b64encode`).
pub fn base64_urlsafe(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The text of a Next.js app-router page's flight data (`self.__next_f.push([1,"..."])` strings, decoded and joined).
pub fn next_flight(html: &str) -> String {
    let re = crate::extract::util::regex_cached(r#"self\.__next_f\.push\(\[1,("(?:[^"\\]|\\.)*")\]\)"#).unwrap();
    re.captures_iter(html).filter_map(|c| serde_json::from_str::<String>(&c[1]).ok()).collect()
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), crate::extract::util::enc(id))
}

/// The page without an item id, and the item id when there is one.
pub fn split_item(url: &str) -> (String, Option<String>) {
    match url.split_once(ITEM) {
        Some((base, id)) => {
            let id = url::form_urlencoded::parse(format!("i={id}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (base.to_string(), id.filter(|i| !i.is_empty()))
        }
        None => (url.to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::Protocol;

    #[test]
    fn helpers() {
        let l = item_link("https://www.radioradicale.it/scheda/742783#x", "2");
        assert_eq!(split_item(&l), ("https://www.radioradicale.it/scheda/742783".into(), Some("2".into())));
        assert_eq!(stream_format("a", "https://x/y/master.m3u8?t=1").protocol, Protocol::M3u8);
        assert_eq!(stream_format("a", "https://x/y/manifest.mpd").protocol, Protocol::Dash);
        assert!(stream_format("a", "https://x/y.mp3").is_audio_only());
        assert_eq!(stream_format("a", "https://x/y").ext, "mp4");
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"a":1}}</script>"#;
        assert_eq!(next_data(html).unwrap()["props"]["a"], 1);
        assert_eq!(captures(r"/(\d+)(?:/(x))?", "/12").unwrap(), vec![Some("/12".into()), Some("12".into()), None]);
        assert_eq!(base64_urlsafe(b"{\"path\": \"/a\"}"), "eyJwYXRoIjogIi9hIn0=");
        assert_eq!(base64_urlsafe(b"\xfb\xff"), "-_8=");
        assert_eq!(base64_urlsafe(b"abc"), "YWJj");
        let flight = r#"<script>self.__next_f.push([1,"{\"video\":{\"id\":1,"])</script><script>self.__next_f.push([1,"\"t\":\"a\\\"b\"}}"])</script>"#;
        assert_eq!(next_flight(flight), r#"{"video":{"id":1,"t":"a\"b"}}"#);
    }
}
