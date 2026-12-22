//! AliExpress live streams and their replays (`live.aliexpress.com/live/<id>`): the HLS replay from the page's
//! `runParams`.

use super::common::js_after;
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

fn live_id(url: &str) -> Option<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://live\.aliexpress\.com/live/(\d+)").unwrap()).captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    live_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = live_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let data = js_after(&page, r"runParams\s*=").ok_or_else(|| {
        if live_id(&final_url).is_none() {
            ExtractError::unavailable(format!("AliExpress: live {id} is gone (the page sends you to {final_url})"))
        } else {
            ExtractError::parse("AliExpress: no runParams in the page")
        }
    })?;
    let m3u8 = jstr(&data, &["replyStreamUrl"]).ok_or_else(|| ExtractError::unavailable("AliExpress: this live has no replay"))?;
    let ts = jnum(&data, &["startTimeLong"]).map(|t| (t / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&data, &["title"]).unwrap_or(id),
        extractor: "AliExpressLive".into(),
        webpage_url: url.into(),
        thumbnail: jstr(&data, &["coverUrl"]),
        uploader: jstr(&data, &["followBar", "name"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::live_id("https://live.aliexpress.com/live/2800002704436634").as_deref(), Some("2800002704436634"));
        assert_eq!(super::live_id("https://www.aliexpress.com/item/1.html"), None);
    }
}
