//! ParlView, the Australian Parliament's video archive (`aph.gov.au/News_and_Events/Watch_Read_Listen/ParlView/video/<id>`),
//! as yt-dlp's Parlview: the VOD API gives the HLS link and the recording's details.

use super::common::rx;
use crate::extract::util::{date_from_unix, jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn id(url: &str) -> Option<String> {
    rx(r"(?i)^https?://(?:www\.)?aph\.gov\.au/News_and_Events/Watch_Read_Listen/ParlView/video/([^/?#]+)")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

/// `04:59:59:24` (hours, minutes, seconds, frames) as seconds, frames dropped.
fn duration(tc: &str) -> Option<f64> {
    let c = rx(r"^(\d+:\d+:\d+):\d+$").captures(tc.trim())?;
    parse_duration(&c[1])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = http.get_json(&format!("https://vodapi.aph.gov.au/api/search/parlview/{id}"), &[]).await?;
    let d = v.get("videoDetails").filter(|d| d.is_object()).ok_or_else(|| ExtractError::unavailable("ParlView: no such video"))?;
    let m3u8 = jstr(d, &["files", "file", "url"]).ok_or_else(|| ExtractError::unavailable("ParlView: this recording has no file"))?;
    let ts = jstr(d, &["recordingFrom"]).and_then(|s| unix_from_iso(&s));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(d, &["parlViewTitle"]).or_else(|| jstr(d, &["title"])).unwrap_or(id),
        extractor: "parlview".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["parlViewDescription"]),
        duration: jstr(d, &["files", "file", "duration"]).and_then(|s| duration(&s)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(d, &["thumbUrl"]),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(id("https://www.aph.gov.au/News_and_Events/Watch_Read_Listen/ParlView/video/3406614").as_deref(), Some("3406614"));
        assert_eq!(id("https://www.aph.gov.au/News_and_Events/Watch_Read_Listen/ParlView/video/SV1394.dv").as_deref(), Some("SV1394.dv"));
        assert!(!matches("https://www.aph.gov.au/News_and_Events"));
        assert_eq!(duration("04:59:59:24"), Some(17999.0));
    }
}
