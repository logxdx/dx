//! Helpers the sites of this batch share: regex lookups, HTML text and attributes, elements by class, Next.js page
//! data, and the HTML5 `<video>`/`<source>` links of a page.

use crate::extract::util::{enc, html_unescape, json_at, url_join};
use crate::extract::Format;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// A compiled regex kept for the life of the process.
pub fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| Regex::new(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Like [`search`], HTML entities decoded, tags stripped and trimmed.
pub fn search_html(text: &str, pats: &[&str]) -> Option<String> {
    search(text, pats).map(|s| clean_html(&s)).filter(|s| !s.is_empty())
}

/// Text of an HTML fragment: tags dropped, `<br>` and `</p>` as line breaks, entities decoded, whitespace tidied.
pub fn clean_html(s: &str) -> String {
    static BR: OnceLock<Regex> = OnceLock::new();
    static TAG: OnceLock<Regex> = OnceLock::new();
    static SP: OnceLock<Regex> = OnceLock::new();
    let s = re(&BR, r"(?i)<br\s*/?>|</p>\s*<p[^>]*>").replace_all(s, "\n");
    let s = re(&TAG, r"(?s)<[^>]+>").replace_all(&s, "");
    let s = html_unescape(&s);
    let s = re(&SP, r"[ \t\r\u{a0}]+").replace_all(&s, " ");
    s.lines().map(str::trim).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// An attribute of one HTML tag, entities decoded.
pub fn attr(tag: &str, name: &str) -> Option<String> {
    let r = Regex::new(&format!(r#"(?is)\s{}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#, regex::escape(name))).ok()?;
    let c = r.captures(tag)?;
    c.get(1).or(c.get(2)).or(c.get(3)).map(|m| html_unescape(m.as_str()))
}

/// Whether an opening tag's `class` attribute holds every class of `classes` (space-separated, like yt-dlp's
/// `get_element_by_class`).
fn has_classes(tag: &str, classes: &str) -> bool {
    let Some(have) = attr(tag, "class") else { return false };
    let have: Vec<&str> = have.split_whitespace().collect();
    classes.split_whitespace().all(|c| have.contains(&c))
}

/// The elements whose class list holds `classes`, as (opening tag, whole element with its matching closing tag), in
/// page order. Nested elements of the same tag name are balanced.
pub fn elements_by_class(html: &str, classes: &str) -> Vec<(String, String)> {
    static OPEN: OnceLock<Regex> = OnceLock::new();
    let mut out = Vec::new();
    for m in re(&OPEN, r#"(?is)<([a-z][a-z0-9]*)\b(?:[^>"']|"[^"]*"|'[^']*')*>"#).captures_iter(html) {
        let whole = m.get(0).unwrap();
        let tag = whole.as_str();
        if !has_classes(tag, classes) {
            continue;
        }
        let name = m[1].to_ascii_lowercase();
        let rest = &html[whole.end()..];
        let end = if tag.ends_with("/>") || matches!(name.as_str(), "img" | "br" | "hr" | "input" | "meta" | "link" | "source") {
            0
        } else {
            closing(rest, &name).unwrap_or(rest.len())
        };
        out.push((tag.to_string(), html[whole.start()..whole.end() + end].to_string()));
    }
    out
}

/// The end (just past `</name>`) of the element whose content starts `rest`, counting nested `<name>` tags.
fn closing(rest: &str, name: &str) -> Option<usize> {
    let r = Regex::new(&format!(r"(?i)<(/?){}\b[^>]*>", regex::escape(name))).ok()?;
    let mut depth = 1usize;
    for m in r.captures_iter(rest) {
        if m[1].is_empty() {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return Some(m.get(0).unwrap().end());
            }
        }
    }
    None
}

/// The inner HTML of the first element whose class list holds `classes`.
pub fn inner_by_class(html: &str, classes: &str) -> Option<String> {
    let (tag, whole) = elements_by_class(html, classes).into_iter().next()?;
    let inner = &whole[tag.len()..];
    let inner = match inner.rfind("</") {
        Some(i) if inner[i..].trim_end().ends_with('>') => &inner[..i],
        _ => inner,
    };
    Some(inner.to_string())
}

/// The text of the first element whose class list holds `classes`.
pub fn text_by_class(html: &str, classes: &str) -> Option<String> {
    inner_by_class(html, classes).map(|s| clean_html(&s)).filter(|s| !s.is_empty())
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), enc(id))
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

/// The `__NEXT_DATA__` JSON of a Next.js page.
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let m = re(&RE, r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#).find(html)?;
    json_at(html, m.end())
}

/// Formats from the page's HTML5 `<video>`/`<audio>` elements (their `src` and their `<source src>`): HLS
/// playlists as HLS, other links as plain files.
pub fn html5_formats(page_url: &str, html: &str) -> Vec<Format> {
    static MEDIA: OnceLock<Regex> = OnceLock::new();
    static SOURCE: OnceLock<Regex> = OnceLock::new();
    let mut links: Vec<(String, Option<String>)> = Vec::new();
    let mut push = |tag: &str| {
        let Some(src) = attr(tag, "src").filter(|s| !s.is_empty() && !s.starts_with("blob:")) else { return };
        let u = url_join(page_url, &src);
        if !links.iter().any(|l| l.0 == u) {
            links.push((u, attr(tag, "type")));
        }
    };
    for m in re(&MEDIA, r"(?is)<(?:video|audio)\b[^>]*>(.*?)</(?:video|audio)>").captures_iter(html) {
        let all = m.get(0).unwrap().as_str();
        push(&all[..all.find('>').map(|i| i + 1).unwrap_or(0)]);
        for s in re(&SOURCE, r"(?is)<source\b[^>]*>").find_iter(&m[1]) {
            push(s.as_str());
        }
    }
    links
        .into_iter()
        .enumerate()
        .map(|(i, (u, mime))| {
            let ext = mime
                .as_deref()
                .and_then(crate::extract::util::mime_ext)
                .map(str::to_string)
                .or_else(|| crate::extract::util::url_ext(&u))
                .unwrap_or_else(|| "mp4".into());
            if ext == "m3u8" {
                Format::hls("hls", &u)
            } else {
                Format::http(&format!("http-{i}"), &u, &ext)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let html = r#"<div class="a b"><div class="x">in</div>t&amp;x</div><span class='video-title'>T</span>"#;
        let e = elements_by_class(html, "a");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].1, r#"<div class="a b"><div class="x">in</div>t&amp;x</div>"#);
        assert_eq!(text_by_class(html, "b a").as_deref(), Some("int&x"));
        assert_eq!(text_by_class(html, "video-title").as_deref(), Some("T"));
        assert!(text_by_class(html, "video").is_none());
        assert_eq!(attr(r#"<li class="video" data-url="/contents/P1">"#, "data-url").as_deref(), Some("/contents/P1"));
        let f = html5_formats("https://s.tv/v/1", r#"<video><source src="a.m3u8" type="application/x-mpegURL"><source src="/b.mp4"></video>"#);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(f[1].url, "https://s.tv/b.mp4");
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"a":1}}}</script>"#;
        assert_eq!(next_data(html).unwrap()["props"]["pageProps"]["a"], 1);
        let l = item_link("https://a.b/r/x#frag", "id 1");
        assert_eq!(split_item(&l), ("https://a.b/r/x".into(), Some("id 1".into())));
        assert_eq!(split_item("https://a/b").1, None);
        assert_eq!(search_html("<h3>a &amp; <b>b</b></h3>", &[r"<h3>(.+?)</h3>"]).as_deref(), Some("a & b"));
    }
}
