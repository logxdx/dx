//! ServusTV and P.M. Wissen (Red Bull Media House): a video (`servustv.com/<section>/v/<id>`, `servustv.com/videos/
//! <id>`, the old `servus.com/(at|de)/p/<slug>/<id>` and `servus.com/tv/videos/<id>`, `pm-wissen.com/videos/<id>`)
//! through Red Bull's player API (HLS or DASH). Videos the broadcaster may not show (youth protection hours, not yet
//! released, licensed for Austria/Germany only) answer with the API's reason.

use super::common::{captures, media, search};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const VALID: &str = r"^https?://(?:www\.)?(?:servus(?:tv)?\.com/(?:(?:at|de)/p(?:age)?/?[^/]+|tv/videos)?|(?:servustv|pm-wissen)\.com/(?:[^/]+/)?v(?:ideos)?)/([aA]{2}-?\w+|\d+-\d+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    captures(VALID, url).and_then(|c| c[1].clone()).map(|s| s.to_uppercase())
}

/// The API's reason for not playing a video, worded like yt-dlp's.
fn refusal(video: &Value) -> ExtractError {
    let errs: Vec<String> = video["playabilityErrors"].as_array().into_iter().flatten().filter_map(|e| jstr(e, &[])).collect();
    if errs.is_empty() {
        return ExtractError::unavailable("ServusTV: no video link and no reason given");
    }
    if errs.iter().any(|e| e == "FSK_BLOCKED") {
        let d = &video["playabilityErrorDetails"]["FSK_BLOCKED"];
        let mut s = String::new();
        if let Some(h) = jnum(d, &["minEveningHour"]) {
            s += &format!(" from {:02}:00", h as u32);
        }
        if let Some(h) = jnum(d, &["maxMorningHour"]) {
            s += &format!(" to {:02}:00", h as u32);
        }
        if let Some(a) = jnum(d, &["minAge"]) {
            s += &format!(" (Minimum age {})", a as u32);
        }
        let msg = if s.is_empty() { "Blocked by FSK with unknown availability".to_string() } else { format!("Only available{s}") };
        return ExtractError::unavailable(format!("ServusTV: {msg}"));
    }
    if errs.iter().any(|e| e == "NOT_YET_AVAILABLE") {
        let from = jstr(video, &["playabilityErrorDetails", "NOT_YET_AVAILABLE", "availableFrom"]).or_else(|| jstr(video, &["currentSunrise"]));
        return ExtractError::unavailable(match from {
            Some(f) => format!("ServusTV: Only available from {f}"),
            None => "ServusTV: Video not yet available with unknown availability".into(),
        });
    }
    if errs.iter().any(|e| e.contains("GEO")) {
        return ExtractError::new("GEO_BLOCKED", format!("ServusTV: this video is not available in your country ({})", errs.join(", ")));
    }
    ExtractError::unavailable(format!("ServusTV: Video unavailable: {}", errs.join(", ")))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut page_url = url.to_string();
    let mut long_description = None;
    if let Ok((final_url, html)) = http.get_text(url, &[]).await {
        if let Some(i) = video_id(&final_url) {
            id = i;
        }
        page_url = final_url;
        long_description = search(&html, &[r#"\\?"long_description\\?"\s*:\s*\\?"((?:[^"\\]|\\[^"])*)\\?""#])
            .map(|s| s.replace("\\\\n", "\n").replace("\\n", "\n"))
            .filter(|s| !s.trim().is_empty());
    }
    let video = http.get_json(&format!("https://api-player.redbull.com/tv?videoId={id}&tenant=stv&locale=de"), &[]).await?;
    let Some(src) = jstr(&video, &["videoUrl"]).filter(|u| u.starts_with("http")) else {
        return Err(refusal(&video));
    };
    let f = if src.contains(".m3u8") {
        Format::hls("hls", &src)
    } else if src.contains(".mpd") {
        Format::dash("dash", &src)
    } else {
        return Err(ExtractError::parse(format!("ServusTV: unsupported video link {src}")));
    };
    let mut m = media(&id, &jstr(&video, &["title"]).unwrap_or_else(|| id.clone()), "Servus", &page_url, vec![f]);
    m.description = long_description.or_else(|| jstr(&video, &["description"]));
    m.duration = jnum(&video, &["duration"]);
    m.timestamp = jstr(&video, &["currentSunrise"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.channel = jstr(&video, &["label"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_refusals() {
        assert_eq!(video_id("https://www.servustv.com/natur/v/aa-28bycqnh92111/").as_deref(), Some("AA-28BYCQNH92111"));
        assert_eq!(video_id("https://www.servustv.com/natur/v/aansszcx3yi9jmlmhdc1/").as_deref(), Some("AANSSZCX3YI9JMLMHDC1"));
        assert_eq!(video_id("https://www.servustv.com/videos/aa-1t6vbu5pw1w12/").as_deref(), Some("AA-1T6VBU5PW1W12"));
        assert_eq!(
            video_id("https://www.servus.com/de/p/Die-Gr%C3%BCnen-aus-Sicht-des-Volkes/AA-1T6VBU5PW1W12/").as_deref(),
            Some("AA-1T6VBU5PW1W12")
        );
        assert_eq!(video_id("https://www.servus.com/at/p/Wie-das-Leben-beginnt/1309984137314-381415152/").as_deref(), Some("1309984137314-381415152"));
        assert_eq!(video_id("https://www.servus.com/tv/videos/1380889096408-1235196658/").as_deref(), Some("1380889096408-1235196658"));
        assert_eq!(video_id("https://www.pm-wissen.com/videos/aa-24mus4g2w2112/").as_deref(), Some("AA-24MUS4G2W2112"));
        assert!(!matches("https://www.servustv.com/natur/"));
        let v: Value = serde_json::from_str(r#"{"playabilityErrors":["FSK_BLOCKED"],"playabilityErrorDetails":{"FSK_BLOCKED":{"minEveningHour":22,"maxMorningHour":6,"minAge":16}}}"#).unwrap();
        assert_eq!(refusal(&v).message, "ServusTV: Only available from 22:00 to 06:00 (Minimum age 16)");
    }
}
