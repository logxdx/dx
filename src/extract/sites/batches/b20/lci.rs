//! LCI / TF1 Info (`tf1info.fr/<rubrique>/<slug>-<id>.html`, the older `lci.fr`): the article's Next.js data names
//! the WAT video (a numeric id, or a UUID on newer pages), and WAT's `mediainfo.tf1.fr/mediainfocombo` answer gives
//! the DASH or HLS manifest, or the reason there is none (geo block, DRM, expired rights).

use super::common::{next_data, page, re};
use crate::extract::util::{date_from_iso, host, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn article_id(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "lci.fr" | "tf1info.fr") || !url.starts_with("http") {
        return None;
    }
    let p = path_parts(url);
    if p.len() < 2 {
        return None;
    }
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^[\w-]+-(\d+)\.html$").captures(p.last()?)?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

/// The WAT id the article's player plays: the first key of `page.tms.videos` (numbers preferred, as yt-dlp).
fn wat_id(next: &Value) -> Option<String> {
    let videos = next["props"]["pageProps"]["page"]["tms"]["videos"].as_object()?;
    videos
        .keys()
        .find(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_digit()))
        .or_else(|| videos.keys().find(|k| k.len() >= 8 && k.chars().all(|c| c.is_ascii_hexdigit() || c == '-')))
        .cloned()
}

/// The error a WAT `mediainfocombo` answer stands for, if it refuses.
fn wat_error(d: &Value) -> Option<ExtractError> {
    let media = &d["media"];
    let desc = jstr(media, &["error_desc"])?;
    let code = jstr(media, &["error_code"]).unwrap_or_default();
    Some(match code.as_str() {
        "GEOBLOCKED" => ExtractError::new("GEO_BLOCKED", format!("LCI: {desc} (this video plays only in France; try --proxy)")),
        "DELIVERY_ERROR" if matches!(d["delivery"]["code"].as_u64(), Some(403 | 500)) => ExtractError::drm("LCI"),
        "DELIVERY_ERROR" => {
            let why = jstr(d, &["delivery", "error"]);
            ExtractError::unavailable(format!("LCI: {}", why.map(|w| format!("{desc}: {w}")).unwrap_or(desc)))
        }
        _ => ExtractError::unavailable(format!("LCI: {desc}")),
    })
}

/// Formats of a WAT answer: its delivery manifest (DASH or HLS).
fn wat_formats(d: &Value) -> Vec<Format> {
    let delivery = &d["delivery"];
    let Some(u) = jstr(delivery, &["url"]).filter(|u| u.starts_with("http")) else { return Vec::new() };
    match jstr(delivery, &["format"]).as_deref() {
        Some("dash" | "mpd") => vec![Format::dash("dash", &u.replace("://das-q1.tf1.fr/", "://das-q1-ssl.tf1.fr/"))],
        Some("hls") => vec![Format::hls("hls", &u)],
        _ => Vec::new(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display_id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = page(http, url, "LCI").await?;
    let next = next_data(&html).ok_or_else(|| ExtractError::parse("LCI: no page data"))?;
    let Some(wat) = wat_id(&next) else {
        if article_id(&final_url).as_deref() != Some(display_id.as_str()) {
            return Err(ExtractError::unavailable("LCI: this video is no longer online"));
        }
        return Err(ExtractError::unavailable("LCI: this article has no video"));
    };
    let info = http.get_json(&format!("https://mediainfo.tf1.fr/mediainfocombo/{wat}?pver=5010000"), &[]).await?;
    if let Some(e) = wat_error(&info) {
        return Err(e);
    }
    let formats = wat_formats(&info);
    if formats.is_empty() {
        if info["delivery"]["drm"].as_bool() == Some(true) {
            return Err(ExtractError::drm("LCI"));
        }
        return Err(ExtractError::unavailable("LCI: no stream for this video"));
    }
    let media = &info["media"];
    let id = jstr(media, &["id"]).or_else(|| media["id"].as_u64().map(|n| n.to_string())).unwrap_or(wat);
    Ok(Extracted::Video(Media {
        title: jstr(media, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "LCI".into(),
        webpage_url: url.to_string(),
        description: jstr(&next, &["props", "pageProps", "page", "description"]),
        channel: jstr(media, &["programName"]),
        duration: media["duration"].as_f64(),
        upload_date: jstr(&info, &["mediametrie", "chapters", "0", "estatS4"]).and_then(|d| date_from_iso(&d)),
        thumbnail: jstr(media, &["preview"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_answers() {
        assert_eq!(
            article_id("https://www.tf1info.fr/replay-lci/videos/video-24h-pujadas-du-vendredi-24-mai-6708-2300831.html").as_deref(),
            Some("2300831")
        );
        assert!(matches("https://www.lci.fr/politique/election-presidentielle-2022-second-tour-j-2-marine-le-pen-et-emmanuel-macron-en-interview-de-lci-vendredi-soir-2217486.html"));
        assert!(!matches("https://www.tf1info.fr/replay-lci/videos/"));
        assert!(!matches("https://www.tf1info.fr/page-2217486.html"));
        assert!(!matches("https://www.tf1.fr/tmc/x/videos/y-2217486.html"));
        let n = json!({"props":{"pageProps":{"page":{"tms":{"videos":{"14113788":{}}}}}}});
        assert_eq!(wat_id(&n).as_deref(), Some("14113788"));
        let u = json!({"props":{"pageProps":{"page":{"tms":{"videos":{"56776ed9-6b19-4fb5-ad03-d00eb503801e":{}}}}}}});
        assert_eq!(wat_id(&u).as_deref(), Some("56776ed9-6b19-4fb5-ad03-d00eb503801e"));
        assert!(wat_id(&json!({"props":{"pageProps":{"page":{"tms":{"videos":{}}}}}})).is_none());
        let geo = json!({"media":{"error_code":"GEOBLOCKED","error_desc":"Hors zone"}});
        assert_eq!(wat_error(&geo).unwrap().code, "GEO_BLOCKED");
        let drm = json!({"media":{"error_code":"DELIVERY_ERROR","error_desc":"x"},"delivery":{"code":403}});
        assert_eq!(wat_error(&drm).unwrap().code, "DRM_PROTECTED");
        let ok = json!({"media":{"title":"x"},"delivery":{"format":"dash","url":"https://das-q1.tf1.fr/a.mpd"}});
        assert!(wat_error(&ok).is_none());
        assert_eq!(wat_formats(&ok)[0].url, "https://das-q1-ssl.tf1.fr/a.mpd");
    }
}
