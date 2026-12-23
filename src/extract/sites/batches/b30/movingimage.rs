//! Moving Image Archive of the National Library of Scotland (`movingimage.nls.uk/film/<id>`): the page's player
//! `file: "<m3u8>"` and its catalogue fields (title, description, running time). The archive sits behind an AWS WAF
//! "Human Verification" challenge that dx doesn't solve: answered BLOCKED.

use super::common::{search, search_html};
use crate::extract::util::{html_unescape, parse_duration, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str()? != "movingimage.nls.uk" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [f, id, ..] if f == "film" => {
            let d: String = id.chars().take_while(|c| c.is_ascii_digit()).collect();
            (!d.is_empty()).then_some(d)
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn field(html: &str, name: &str) -> Option<String> {
    search_html(html, &[&format!(r#"<span\s+class="field_title">{name}:</span>\s*<span\s+class="field_content">([^<]+)</span>"#)])
}

/// The AWS WAF challenge page (HTTP 202/405 with `awsWafCookieDomainList` / "Human Verification").
fn is_waf(body: &str) -> bool {
    body.contains("awsWafCookieDomainList") || body.contains("<title>Human Verification</title>") || body.contains("gokuProps")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut req = http.client().get(url).header("User-Agent", &http.user_agent);
    if let Some(c) = http.cookie_header(url) {
        req = req.header("Cookie", c);
    }
    let r = req
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("Moving Image Archive: {e}")))?;
    let status = r.status().as_u16();
    let html = r.text().await.unwrap_or_default();
    if is_waf(&html) {
        return Err(ExtractError::blocked("movingimage.nls.uk"));
    }
    if status >= 400 {
        return Err(ExtractError::new(if status == 404 { "NOT_FOUND" } else { "HTTP_STATUS" }, format!("Moving Image Archive answered {status}")));
    }
    let m3u8 = search(&html, &[r#"file\s*:\s*"([^"]+)""#]).ok_or_else(|| ExtractError::unavailable("Moving Image Archive: no player on this page"))?;
    let title = field(&html, "Title").map(|t| t.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']')).to_string()).unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "MovingImage".into(),
        webpage_url: url.to_string(),
        description: field(&html, "Description"),
        duration: field(&html, "Running time").and_then(|d| running_time(&d)),
        thumbnail: search(&html, &[r"image\s*:\s*'([^']+)'"]),
        formats: vec![Format::hls("hls", &html_unescape(&m3u8))],
        ..Default::default()
    }))
}

/// Seconds from "15 mins", "1 hour 2 mins 30 secs", or a clock.
fn running_time(s: &str) -> Option<f64> {
    let s = s.trim();
    let re = regex::Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*(h|hours?|hrs?|m|mins?|minutes?|s|secs?|seconds?)\b").ok()?;
    let mut total = 0.0;
    let mut any = false;
    for c in re.captures_iter(s) {
        let n: f64 = c[1].parse().ok()?;
        let unit = c[2].to_ascii_lowercase();
        total += n * if unit.starts_with('h') { 3600.0 } else if unit.starts_with('m') { 60.0 } else { 1.0 };
        any = true;
    }
    if any {
        Some(total)
    } else {
        parse_duration(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_fields_and_waf() {
        assert_eq!(video_id("http://movingimage.nls.uk/film/3561").as_deref(), Some("3561"));
        assert!(!matches("http://movingimage.nls.uk/search"));
        let html = r#"<span class="field_title">Title:</span> <span class="field_content">SHETLAND WOOL</span>
            <span class="field_title">Running time:</span> <span class="field_content">15 mins</span>"#;
        assert_eq!(field(html, "Title").as_deref(), Some("SHETLAND WOOL"));
        assert_eq!(field(html, "Running time").and_then(|d| running_time(&d)), Some(900.0));
        assert_eq!(running_time("1 hour 2 mins"), Some(3720.0));
        assert!(is_waf("<title>Human Verification</title><script>window.awsWafCookieDomainList = [];"));
    }
}
