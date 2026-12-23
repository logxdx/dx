//! Helpers the sites of this batch share: regex lookups, Next.js page data, `#dx-item=` links for playlist entries
//! that a second call extracts alone, HTML5 `<video>`/`<source>` links, and the bitrate an Icecast stream announces.

use crate::extract::util::{enc, html_unescape, json_at, url_join};
use crate::extract::{Format, Http};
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
    let s = html_unescape(&named_entities(&s));
    let s = re(&SP, r"[ \t\r\u{a0}]+").replace_all(&s, " ");
    s.lines().map(str::trim).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// The named HTML entities of European text that the shared unescaper leaves alone (`&ouml;`, `&szlig;`, `&ndash;`).
fn named_entities(s: &str) -> String {
    const NAMED: [(&str, &str); 24] = [
        ("&auml;", "ä"), ("&ouml;", "ö"), ("&uuml;", "ü"), ("&Auml;", "Ä"), ("&Ouml;", "Ö"), ("&Uuml;", "Ü"), ("&szlig;", "ß"),
        ("&eacute;", "é"), ("&egrave;", "è"), ("&aacute;", "á"), ("&agrave;", "à"), ("&oacute;", "ó"), ("&iacute;", "í"),
        ("&ntilde;", "ñ"), ("&ccedil;", "ç"), ("&ndash;", "–"), ("&mdash;", "—"), ("&hellip;", "…"), ("&laquo;", "«"),
        ("&raquo;", "»"), ("&bdquo;", "„"), ("&ldquo;", "“"), ("&rdquo;", "”"), ("&euro;", "€"),
    ];
    if !s.contains('&') {
        return s.to_string();
    }
    NAMED.iter().fold(s.to_string(), |acc, (k, v)| acc.replace(k, v))
}

/// The `__NEXT_DATA__` JSON of a Next.js page.
pub fn next_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let m = re(&RE, r#"<script[^>]+id=["']__NEXT_DATA__["'][^>]*>"#).find(html)?;
    json_at(html, m.end())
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

/// The media links of the page's HTML5 `<video>`/`<audio>` elements (their `src` and their `<source src>`), as
/// (absolute link, MIME type, label) in page order, without repeats.
pub fn html5_sources(page_url: &str, html: &str) -> Vec<(String, Option<String>, Option<String>)> {
    static MEDIA: OnceLock<Regex> = OnceLock::new();
    static SOURCE: OnceLock<Regex> = OnceLock::new();
    let mut out: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    let push = |tag: &str, out: &mut Vec<(String, Option<String>, Option<String>)>| {
        let Some(src) = attr(tag, "src").filter(|s| !s.is_empty() && !s.starts_with("blob:")) else { return };
        let u = url_join(page_url, &src);
        if !out.iter().any(|o| o.0 == u) {
            out.push((u, attr(tag, "type"), attr(tag, "label").or_else(|| attr(tag, "title")).or_else(|| attr(tag, "res"))));
        }
    };
    for m in re(&MEDIA, r"(?is)<(?:video|audio)\b[^>]*>(.*?)</(?:video|audio)>").captures_iter(html) {
        let open_end = m.get(0).unwrap().as_str().find('>').map(|i| i + 1).unwrap_or(0);
        push(&m.get(0).unwrap().as_str()[..open_end], &mut out);
        for s in re(&SOURCE, r"(?is)<source\b[^>]*>").find_iter(&m[1]) {
            push(s.as_str(), &mut out);
        }
    }
    out
}

/// An attribute of one HTML tag, entities decoded.
pub fn attr(tag: &str, name: &str) -> Option<String> {
    let r = Regex::new(&format!(r#"(?is)\s{name}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)).ok()?;
    let c = r.captures(tag)?;
    c.get(1).or(c.get(2)).or(c.get(3)).map(|m| html_unescape(m.as_str()))
}

/// Formats from [`html5_sources`]: HLS playlists as HLS, other links as plain files (height from a `720p` label).
pub fn html5_formats(page_url: &str, html: &str) -> Vec<Format> {
    let mut formats = Vec::new();
    for (i, (u, mime, label)) in html5_sources(page_url, html).into_iter().enumerate() {
        let ext = mime
            .as_deref()
            .and_then(crate::extract::util::mime_ext)
            .map(str::to_string)
            .or_else(|| crate::extract::util::url_ext(&u))
            .unwrap_or_else(|| "mp4".into());
        if ext == "m3u8" {
            formats.push(Format::hls("hls", &u));
            continue;
        }
        let id = label.clone().unwrap_or_else(|| format!("http-{i}"));
        let mut f = Format::http(&id, &u, &ext);
        f.height = label.as_deref().and_then(|l| search(l, &[r"(\d{3,4})[pP]"])).and_then(|h| h.parse().ok());
        if mime.as_deref().is_some_and(|m| m.starts_with("audio/")) {
            f.vcodec = Some("none".into());
        }
        formats.push(f);
    }
    formats
}

/// What an Icecast/SHOUTcast stream says about itself in its response headers: (MIME type, kbit/s, sample rate).
/// The stream is closed as soon as the headers are in.
pub async fn icy_info(http: &Http, url: &str) -> (Option<String>, Option<f64>, Option<u32>) {
    let req = http.client().get(url).header("Icy-MetaData", "0").timeout(std::time::Duration::from_secs(8));
    let Ok(r) = req.send().await else { return (None, None, None) };
    if !r.status().is_success() {
        return (None, None, None);
    }
    let h = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let info = h("ice-audio-info").unwrap_or_default();
    let field = |k: &str| info.split(';').find_map(|p| p.trim().strip_prefix(k)).and_then(|v| v.trim().parse::<f64>().ok());
    let br = h("icy-br").and_then(|b| b.split(',').next()?.trim().parse::<f64>().ok()).or_else(|| field("ice-bitrate="));
    let sr = h("icy-sr").and_then(|s| s.trim().parse::<u32>().ok()).or_else(|| field("ice-samplerate=").map(|s| s as u32));
    let ct = h("content-type").map(|c| c.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
    (ct, br.filter(|b| *b > 0.0), sr)
}

/// The codec name dx reports for an audio MIME type or file extension.
pub fn audio_codec(kind: &str) -> Option<&'static str> {
    Some(match kind.trim().to_ascii_lowercase().as_str() {
        "audio/mpeg" | "audio/mp3" | "mp3" => "mp3",
        "audio/aac" | "audio/aacp" | "aac" | "m4a" | "audio/mp4" | "audio/x-m4a" => "aac",
        "audio/ogg" | "ogg" | "oga" => "vorbis",
        "opus" | "audio/opus" => "opus",
        "flac" | "audio/flac" => "flac",
        "wav" | "audio/wav" => "pcm",
        _ => return None,
    })
}

/// Gives every format an id no other format before it has (`hls`, `hls-2`, ...).
pub fn unique_ids(formats: &mut [Format]) {
    for i in 1..formats.len() {
        let base = formats[i].format_id.clone();
        let mut n = 2;
        while formats[..i].iter().any(|f| f.format_id == formats[i].format_id) {
            formats[i].format_id = format!("{base}-{n}");
            n += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let l = item_link("https://a.b/post/x#frag", "id 1");
        assert_eq!(split_item(&l), ("https://a.b/post/x".into(), Some("id 1".into())));
        assert_eq!(split_item("https://a/b").1, None);
        let html = r#"<video poster="p.jpg" src="/v/a.mp4"><source src="b.m3u8" type="application/x-mpegURL"><source src='//cdn.x/c.mp4' label="720p"></video>"#;
        let s = html5_sources("https://site.tv/watch/1", html);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].0, "https://site.tv/v/a.mp4");
        assert_eq!(s[1].0, "https://site.tv/watch/b.m3u8");
        assert_eq!(s[2].0, "https://cdn.x/c.mp4");
        let f = html5_formats("https://site.tv/watch/1", html);
        assert_eq!(f[1].protocol, crate::extract::Protocol::M3u8);
        assert_eq!(f[2].height, Some(720));
        assert_eq!(clean_html("<p>a&amp;b</p><p> c </p>"), "a&b\nc");
        assert_eq!(clean_html("Kl&ouml;&szlig;e"), "Klöße");
        assert_eq!(audio_codec("audio/aac"), Some("aac"));
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"a":1}}}</script>"#;
        assert_eq!(next_data(html).unwrap()["props"]["pageProps"]["a"], 1);
    }
}
