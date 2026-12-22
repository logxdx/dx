//! Alibaba product pages (`alibaba.com/product-detail/<slug>_<id>.html`): the product's video, from the page's
//! `window.detailData`. Alibaba often answers automated visits with a slider check, reported as BLOCKED.

use super::common::js_after;
use crate::extract::util::{jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

fn product_id(url: &str) -> Option<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?alibaba\.com/product-detail/[\w-]+_(\d+)\.html").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    product_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = product_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let Some(data) = js_after(&page, r"window\.detailData\s*=") else {
        if page.contains("_____tmd_____") || page.contains("punish") {
            return Err(ExtractError::blocked("alibaba.com"));
        }
        return Err(ExtractError::parse("Alibaba: no detail data in the page"));
    };
    let product = &data["globalData"]["product"];
    let video = product["mediaItems"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["type"] == "video" && !m["videoId"].is_null())
        .ok_or_else(|| ExtractError::unavailable(format!("Alibaba: product {display_id} has no video")))?;
    let mut formats = Vec::new();
    for (i, v) in video["videoUrl"].as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(v, &["videoUrl"]).filter(|u| u.starts_with("http") || u.starts_with("//")) else { continue };
        let id = jstr(v, &["definition"]).unwrap_or_else(|| format!("mp4-{i}"));
        let mut f = Format::http(&id, &crate::extract::util::abs_url(&u), "mp4");
        f.tbr = ju64(v, &["bitrate"]).map(|b| b as f64);
        f.width = ju64(v, &["width"]).map(|w| w as u32);
        f.height = ju64(v, &["height"]).map(|h| h as u32);
        f.filesize = ju64(v, &["length"]);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Alibaba: the product video has no playable link"));
    }
    Ok(Extracted::Video(Media {
        id: jstr(video, &["videoId"]).unwrap_or(display_id.clone()),
        title: jstr(product, &["subject"]).unwrap_or(display_id),
        extractor: "alibaba".into(),
        webpage_url: url.into(),
        duration: ju64(video, &["duration"]).map(|d| d as f64),
        thumbnail: jstr(video, &["videoCoverUrl"]).map(|t| crate::extract::util::abs_url(&t)),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(
            super::product_id("https://www.alibaba.com/product-detail/Kids-Entertainment-Bouncer-Bouncy-Castle-Waterslide_1601271126969.html").as_deref(),
            Some("1601271126969")
        );
        assert_eq!(super::product_id("https://www.alibaba.com/trade/search?x=1"), None);
    }
}
