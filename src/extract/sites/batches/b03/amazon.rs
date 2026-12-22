//! Amazon product pages (`amazon.<tld>/.../dp/<asin>`, `/gp/product/<asin>`): the product's videos as a list (each
//! entry is the page with `#dx-video=<id>`, which resolves to that one video); and customer review videos
//! (`/gp/customer-reviews/<id>`), which Amazon now shows only to signed-in visitors.

use super::common::clean_html;
use crate::extract::util::{html_title, json_at, jstr, ju64, meta, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;

const ITEM: &str = "#dx-video=";

#[derive(Debug, PartialEq)]
enum Kind {
    Store(String),
    Review(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^https?://(?:www\.)?amazon\.(?:[a-z]{2,3})(?:\.[a-z]{2})?/(?:(?:[^/]+/)?(?:dp|gp/product)/([^/&#$?]+)|gp/customer-reviews/([^/&#$?]+))").unwrap()
    });
    let c = re.captures(url)?;
    if let Some(m) = c.get(1) {
        // amazon.in/minitv is another site.
        return (!url.contains("/minitv")).then(|| Kind::Store(m.as_str().to_string()));
    }
    Some(Kind::Review(c.get(2)?.as_str().to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn check_page(final_url: &str, page: &str) -> Result<()> {
    if final_url.contains("/ap/signin") || final_url.contains("/nojavascript") {
        return Err(ExtractError::login("Amazon shows this page only to signed-in visitors; pass --cookies of a signed-in session"));
    }
    if page.contains("/errors/validateCaptcha") || page.contains("api-services-support@amazon.com") {
        return Err(ExtractError::blocked("amazon"));
    }
    Ok(())
}

/// Every `parseJSON('...')` blob in the page, decoded (the image block's videos live in one of them).
fn parse_json_blobs(page: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for (i, _) in page.match_indices("parseJSON('") {
        let start = i + "parseJSON('".len();
        // The blob is JSON inside a single-quoted JS string: undo the `\'` escapes before parsing.
        let rest = &page[start..];
        let Some(end) = find_js_string_end(rest) else { continue };
        let raw = rest[..end].replace("\\'", "'");
        if let Some(v) = json_at(&raw, 0) {
            out.push(v);
        }
    }
    out
}

fn find_js_string_end(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'\'' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

struct Video {
    id: String,
    /// The same video's links (an HLS master and a 480p MP4, from the page's two copies of the list).
    urls: Vec<String>,
    title: Option<String>,
    thumb: Option<String>,
    duration: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
}

fn videos(page: &str) -> Vec<Video> {
    let mut objs = Vec::new();
    let blobs = parse_json_blobs(page);
    for b in &blobs {
        crate::extract::util::find_objects_with(b, "isVideo", &mut objs);
    }
    let mut out: Vec<Video> = Vec::new();
    for v in objs {
        if v["isVideo"].as_bool() != Some(true) {
            continue;
        }
        let Some(url) = jstr(v, &["url"]) else { continue };
        let id = jstr(v, &["mediaObjectId"]).or_else(|| jstr(v, &["marketPlaceID"])).unwrap_or_else(|| format!("{}", out.len() + 1));
        if let Some(x) = out.iter_mut().find(|x| x.id == id) {
            if !x.urls.contains(&url) {
                x.urls.push(url);
            }
            continue;
        }
        out.push(Video {
            id,
            urls: vec![url],
            title: jstr(v, &["title"]),
            thumb: jstr(v, &["slateUrl"]).or_else(|| jstr(v, &["thumbUrl"])).or_else(|| jstr(v, &["thumb"])),
            duration: ju64(v, &["durationSeconds"]).map(|d| d as f64),
            width: ju64(v, &["videoWidth"]).map(|w| w as u32),
            height: ju64(v, &["videoHeight"]).map(|h| h as u32),
        });
    }
    out
}

fn format_for(url: &str) -> Format {
    if url_ext(url).as_deref() == Some("m3u8") {
        Format::hls("hls", url)
    } else {
        Format::http("mp4", url, "mp4")
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (base, item) = match url.split_once(ITEM) {
        Some((b, i)) => (b, Some(i)),
        None => (url, None),
    };
    match kind(base).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Store(asin) => store(http, base, &asin, item).await,
        Kind::Review(id) => review(http, base, &id).await,
    }
}

async fn store(http: &Http, url: &str, asin: &str, item: Option<&str>) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    check_page(&final_url, &page)?;
    let vids = videos(&page);
    let product = Regex::new(r#"(?s)<span[^>]+id="productTitle"[^>]*>(.*?)</span>"#)
        .unwrap()
        .captures(&page)
        .map(|c| clean_html(&c[1]))
        .filter(|t| !t.is_empty())
        .or_else(|| meta(&page, &["title"]))
        .or_else(|| html_title(&page))
        .unwrap_or_else(|| asin.to_string());
    if let Some(item) = item {
        let v = vids.into_iter().find(|v| v.id == item).ok_or_else(|| ExtractError::unavailable(format!("Amazon: video {item} is no longer on {asin}")))?;
        let formats = v
            .urls
            .iter()
            .map(|u| {
                let mut f = format_for(u);
                if f.protocol == crate::extract::Protocol::Https {
                    f.width = v.width;
                    f.height = v.height;
                }
                f
            })
            .collect();
        return Ok(Extracted::Video(Media {
            id: v.id.clone(),
            title: v.title.unwrap_or_else(|| product.clone()),
            extractor: "amazonstore".into(),
            webpage_url: format!("{url}{ITEM}{}", v.id),
            thumbnail: v.thumb,
            duration: v.duration,
            playlist: Some(product),
            playlist_id: Some(asin.to_string()),
            formats,
            ..Default::default()
        }));
    }
    if vids.is_empty() {
        return Err(ExtractError::unavailable(format!("Amazon: product {asin} has no videos")));
    }
    let entries = vids
        .into_iter()
        .map(|v| Entry { url: format!("{url}{ITEM}{}", v.id), id: Some(v.id), title: v.title, duration: v.duration, uploader: None })
        .collect();
    Ok(Extracted::Playlist(Playlist { id: asin.into(), title: product, extractor: "amazonstore".into(), webpage_url: url.into(), uploader: None, entries }))
}

/// The inner HTML of the first element whose attribute `attr` is `value` (up to its first closing tag of that name).
fn element_by_attr<'a>(page: &'a str, attr: &str, value: &str) -> Option<&'a str> {
    let re = Regex::new(&format!(r#"<(\w+)[^>]*\b{attr}="{}"[^>]*>"#, regex::escape(value))).ok()?;
    let c = re.captures(page)?;
    let start = c.get(0)?.end();
    let tag = c.get(1)?.as_str();
    let rest = &page[start..];
    // Count nested tags of the same name.
    let open = Regex::new(&format!(r"(?i)<{tag}\b|</{tag}>")).ok()?;
    let mut depth = 1;
    for m in open.find_iter(rest) {
        if m.as_str().starts_with("</") {
            depth -= 1;
            if depth == 0 {
                return Some(&rest[..m.start()]);
            }
        } else {
            depth += 1;
        }
    }
    Some(rest)
}

async fn review(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    check_page(&final_url, &page)?;
    let body = element_by_attr(&page, "data-hook", "review-body").ok_or_else(|| ExtractError::unavailable("Amazon: review body not found"))?;
    let mut formats = Vec::new();
    if let Some(c) = Regex::new(r#"data-video-url="([^"]+)""#).unwrap().captures(body) {
        formats.push(Format::hls("hls", &crate::extract::util::html_unescape(&c[1])));
    }
    if let Some(c) = Regex::new(r#"<input[^>]+\bvalue="([^"]+)"[^>]+\bclass="video-url""#).unwrap().captures(body) {
        formats.push(Format::http("http-mp4", &crate::extract::util::html_unescape(&c[1]), "mp4"));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Amazon: no video in this customer review"));
    }
    let title = element_by_attr(&page, "data-hook", "review-title").map(clean_html).filter(|t| !t.is_empty()).or_else(|| html_title(&page)).unwrap_or_else(|| id.into());
    let desc = Regex::new(r#"(?s)<span(?:\s+class="cr-original-review-content")?>(.+?)</span>"#).unwrap().captures_iter(body).last().map(|c| clean_html(&c[1]));
    let uploader = Regex::new(r#"(?s)<span[^>]+class="a-profile-name"[^>]*>(.*?)</span>"#).unwrap().captures(&page).map(|c| clean_html(&c[1]));
    let thumb = Regex::new(r#"data-thumbnail-url="([^"]+)""#).unwrap().captures(body).map(|c| c[1].to_string());
    Ok(Extracted::Video(Media {
        id: id.into(),
        title,
        extractor: "amazonreviews".into(),
        webpage_url: url.into(),
        description: desc,
        uploader,
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://www.amazon.co.uk/dp/B098XNCHLD/"), Some(Kind::Store("B098XNCHLD".into())));
        assert_eq!(kind("https://www.amazon.in/Sony-WH-1000XM4-Cancelling-Headphones-Bluetooth/dp/B0863TXGM3"), Some(Kind::Store("B0863TXGM3".into())));
        assert_eq!(kind("https://www.amazon.com/gp/product/B0845NXCXF?th=1"), Some(Kind::Store("B0845NXCXF".into())));
        assert_eq!(kind("https://www.amazon.com/gp/customer-reviews/R10VE9VUSY19L3/ref=cm_cr_arp_d_rvw_ttl"), Some(Kind::Review("R10VE9VUSY19L3".into())));
        assert_eq!(kind("https://www.amazon.in/minitv/tp/75fe3a75-b8fe-4499-8100-5c9424344840"), None);
        assert_eq!(kind("https://www.amazon.com/"), None);
    }

    #[test]
    fn page_videos() {
        let page = r#"'videos': A.$.parseJSON('[{"isVideo":true,"title":"Rock\'n roll","url":"https://m.media-amazon.com/x/default.jobtemplate.mp4.480.mp4","mediaObjectId":"04ca","durationSeconds":45,"videoHeight":"480","videoWidth":"854"},{"isVideo":false,"url":"https://x/i.jpg"}]'),"#;
        let v = videos(page);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "04ca");
        assert_eq!(v[0].title.as_deref(), Some("Rock'n roll"));
        assert_eq!(v[0].height, Some(480));
        assert_eq!(v[0].urls.len(), 1);
    }

    #[test]
    fn elements() {
        let p = r#"<div data-hook="review-body"><span>a<span>b</span></span></div><p>x</p>"#;
        assert_eq!(element_by_attr(p, "data-hook", "review-body"), Some("<span>a<span>b</span></span>"));
    }
}
