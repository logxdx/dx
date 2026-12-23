//! PeekVids and PlayVids (`peekvids.com/<cat>/<slug>/<id>`, `playvids.com/<id>/<slug>`, `playvids.com/v/<id>`,
//! `.../embed/<id>`): the player's HLS `<source>`, or on older pages the per-height files of the `v-alt` JSON, with the
//! page's JSON-LD details.

use super::common::{find_all, search, search_html};
use crate::extract::util::{date_from_unix, html_unescape, json_ld, jstr, meta, parse_duration, path_parts, query_param, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

/// (domain, display id).
fn parse(url: &str) -> Option<(&'static str, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &String| !s.is_empty();
    match u.host_str()? {
        "peekvids.com" | "www.peekvids.com" => {
            if p.first().map(String::as_str) == Some("embed") && p.len() == 1 {
                return query_param(url, "v").filter(|v| !v.is_empty()).map(|v| ("peekvids.com", v));
            }
            (p.len() >= 3).then(|| p[2].clone()).filter(ok).map(|id| ("peekvids.com", id))
        }
        "playvids.com" | "www.playvids.com" => {
            let first = p.first()?;
            let short = first.len() <= 2 && first.chars().all(|c| c.is_alphanumeric() || c == '_');
            let id = if first == "embed" || (short && p.len() >= 2) { p.get(1)? } else { first };
            Some(("playvids.com", id.clone())).filter(|(_, i)| ok(i))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn video_object(html: &str) -> Option<Value> {
    json_ld(html).into_iter().find(|v| v["@type"].as_str() == Some("VideoObject"))
}

/// Formats from the old `v-alt` answer (`data-src<height>` keys).
fn alt_formats(srcs: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (k, v) in srcs.as_object().into_iter().flatten() {
        let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
        let Some(h) = k.strip_prefix("data-src").filter(|h| h.len() >= 3 && h.chars().all(|c| c.is_ascii_digit())) else { continue };
        let mut f = Format::http(h, u, "mp4");
        f.height = h.parse().ok();
        out.push(f);
    }
    out
}

/// Formats from the player's `<source>` tags.
fn source_formats(html: &str) -> Vec<Format> {
    let Some(video) = search(html, &[r#"(?s)(<video\b[^>]*\bid="player".*?</video>)"#, r"(?s)(<video\b.*?</video>)"]) else { return Vec::new() };
    let mut out = Vec::new();
    for (i, src) in find_all(&video, r#"<source\b[^>]*\bsrc="([^"]+)""#).into_iter().enumerate() {
        let u = html_unescape(&src);
        if url_ext(&u).as_deref() == Some("m3u8") || u.contains(".m3u8") {
            out.push(Format::hls("hls", &u));
        } else {
            out.push(Format::http(&format!("http-{i}"), &u, "mp4"));
        }
    }
    out
}

/// `<span>Name:</span> a b c</li>` lists (categories, tags).
fn cat_tags(html: &str, name: &str) -> Vec<String> {
    let l = search(html, &[&format!(r"(?s)<span\b[^>]*>\s*{}\s*:\s*</span>(.+?)</li>", regex::escape(name))]).unwrap_or_default();
    // Comma-separated links; tags may hold spaces (`Masturbation Solo`).
    let text = super::common::strip_tags(&l);
    let sep = if text.contains(',') { ',' } else { '\n' };
    text.split(sep)
        .flat_map(|t| if sep == '\n' { t.split_whitespace().map(str::to_string).collect::<Vec<_>>() } else { vec![t.split_whitespace().collect::<Vec<_>>().join(" ")] })
        .map(|t| html_unescape(&t))
        .filter(|t| !t.is_empty())
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (domain, display_id) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = match http.get_text(url, &[]).await {
        Ok(r) => r,
        Err(e) if e.code == "RATE_LIMITED" => return Err(ExtractError::blocked(domain)),
        Err(e) => return Err(e),
    };
    if html.contains(">Rate Limit Exceeded") {
        return Err(ExtractError::blocked(domain));
    }
    let h1 = search_html(&html, &[r"(?s)<h1\b[^>]*>(.+?)</h1>"]);
    let short = search(&html, &[r#"(?s)<video\b[^>]+\bdata-id\s*=\s*["']?([\w-]+)"#]);
    let mut formats = Vec::new();
    if let Some(s) = &short {
        if let Ok(srcs) = http.get_json(&format!("https://www.{domain}/v-alt/{s}"), &[("Referer", &page)]).await {
            formats = alt_formats(&srcs);
        }
    }
    if formats.is_empty() {
        formats = source_formats(&html);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{domain}: video not found")));
    }
    let id = short
        .or_else(|| search(&html, &[r"get_related_videos/(\d+)", r"/thumbs/\d+/(\d+)/"]))
        .unwrap_or_else(|| display_id.clone());
    let ld = video_object(&html).unwrap_or_default();
    let raw_title = jstr(&ld, &["name"]).map(|t| html_unescape(&t)).or(h1).unwrap_or_else(|| display_id.clone());
    let title = regex::Regex::new(r"\s*[,-][^,-]+$").map(|re| re.replace(&raw_title, "").into_owned()).unwrap_or(raw_title.clone());
    let title = if title.trim().is_empty() { raw_title } else { title };
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    let duration = jstr(&ld, &["duration"]).and_then(|d| parse_duration(&if d.starts_with('T') { format!("P{d}") } else { d }));
    let thumb = match &ld["thumbnailUrl"] {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(|v| v.as_str().map(str::to_string)),
        _ => None,
    }
    .or_else(|| meta(&html, &["og:image"]));
    let detail = search(&html, &[r#"(?s)class="[^"]*\bdetail-video-block\b[^"]*"[^>]*>(.*?)</ul>"#, r#"(?s)class="[^"]*\bdetail-block\b[^"]*"[^>]*>(.*?)</ul>"#])
        .unwrap_or_default();
    let mut tags = cat_tags(&detail, "Categories");
    tags.extend(cat_tags(&detail, "Tags"));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: if domain == "peekvids.com" { "PeekVids".into() } else { "PlayVids".into() },
        webpage_url: page,
        uploader: search_html(&html, &[r#"[Uu]ploaded\s+by\s(.+?)""#]),
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jstr(&ld, &["interactionCount"]).and_then(|v| v.parse().ok()),
        thumbnail: thumb,
        tags,
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(
            parse("https://peekvids.com/pc/dane-jones-cute-redhead-with-perfect-tits-with-mini-vamp/BSyLMbN0YCd"),
            Some(("peekvids.com", "BSyLMbN0YCd".into()))
        );
        assert_eq!(parse("https://peekvids.com/embed?v=BSyLMbN0YCd").map(|p| p.1).as_deref(), Some("BSyLMbN0YCd"));
        assert_eq!(parse("https://www.playvids.com/U3pBrYhsjXM/pc/dane-jones").map(|p| p.1).as_deref(), Some("U3pBrYhsjXM"));
        assert_eq!(parse("https://www.playvids.com/es/U3pBrYhsjXM/pc/dane-jones").map(|p| p.1).as_deref(), Some("U3pBrYhsjXM"));
        assert_eq!(parse("https://www.playvids.com/embed/U3pBrYhsjXM").map(|p| p.1).as_deref(), Some("U3pBrYhsjXM"));
        assert_eq!(parse("https://www.playvids.com/v/47iUho33toY").map(|p| p.1).as_deref(), Some("47iUho33toY"));
        assert!(parse("https://www.playvids.com/").is_none());
        assert!(parse("https://peekvids.com/pc/x").is_none());
    }

    #[test]
    fn sources() {
        let f = alt_formats(&json!({"data-src480": "https://c/480.mp4", "data-src1080": "https://c/1080.mp4", "poster": "https://c/p.jpg"}));
        assert_eq!(f.len(), 2);
        let h = r#"<video id="player" style="x"><source src="https://cdn/u/master.m3u8?seclink=a&amp;sectime=1" type="application/x-mpegURL"/></video>"#;
        let f = source_formats(h);
        assert_eq!((f[0].format_id.as_str(), f[0].url.as_str()), ("hls", "https://cdn/u/master.m3u8?seclink=a&sectime=1"));
        assert_eq!(cat_tags(r#"<li><span class="x">Tags:</span> <a>a</a> <a>b</a></li>"#, "Tags"), vec!["a", "b"]);
        assert_eq!(cat_tags("<li><span>Tags:</span> <a>Solo</a>,\n <a>hd porn</a></li>", "Tags"), vec!["Solo", "hd porn"]);
    }
}
