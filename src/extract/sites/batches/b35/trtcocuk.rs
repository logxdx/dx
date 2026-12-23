//! TRT Çocuk videos (`trtcocuk.net.tr/video/<slug>`): the page's Nuxt payload names the episode's HLS stream.

use super::common::{jint, re};
use super::js::nuxt_payload;
use crate::extract::util::{date_from_unix, html_title, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://www\.trtcocuk\.net\.tr/video/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let nuxt = nuxt_payload(&page, "__NUXT__").ok_or_else(|| ExtractError::parse("TRT Çocuk: no page data"))?;
    let data = &nuxt["data"][0]["data"];
    // `video` is the stream link, sometimes JSON-quoted a second time.
    let video = match &data["video"] {
        Value::String(s) => serde_json::from_str::<String>(s).unwrap_or_else(|_| s.clone()),
        _ => return Err(ExtractError::unavailable("TRT Çocuk: no video on this page")),
    };
    let ts = jstr(data, &["publishedDate"]).and_then(|d| unix_from_iso(&d));
    let title = html_title(&page).or_else(|| jstr(data, &["title"])).unwrap_or(slug.clone());
    Ok(Extracted::Video(Media {
        id: jint(data, &["id"]).map(|i| i.to_string()).unwrap_or(slug),
        title,
        extractor: "TrtCocukVideo".into(),
        webpage_url: url.into(),
        channel: jstr(data, &["show", "0", "title"]).or_else(|| data["show"][0]["title"].as_str().map(str::to_string)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::hls("hls", &video)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert_eq!(super::slug("https://www.trtcocuk.net.tr/video/kaptan-pengu-ve-arkadaslari-1").as_deref(), Some("kaptan-pengu-ve-arkadaslari-1"));
        assert!(!super::matches("https://www.trtcocuk.net.tr/oyun/x"));
    }
}
