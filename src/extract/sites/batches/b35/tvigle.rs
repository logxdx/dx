//! Tvigle (`tvigle.ru/<section>/.../<slug>/`, `cloud.tvigle.ru/video/<id>`): Russian internet TV, through the
//! cloud player's API (HLS, DASH and MP4 files by codec); outside Russia it answers with a geo-block message.

use super::common::{age_limit, re, search};
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

/// (display slug, video id).
fn ids(url: &str) -> Option<(Option<String>, Option<String>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(?:tvigle\.ru/(?:[^/]+/)+([^/]+)/$|cloud\.tvigle\.ru/video/(\d+))").captures(url)?;
    Some((c.get(1).map(|m| m.as_str().to_string()), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (display, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let id = match id {
        Some(i) => i,
        None => {
            let (_, page) = http.get_text(url, &[]).await?;
            search(&page, &[r#"<div[^>]+class=["']player["'][^>]+id=["'](\d+)"#, r#"cloudId\s*=\s*["'](\d+)"#, r#"class="video-preview current_playing" id="(\d+)""#])
                .ok_or_else(|| ExtractError::unavailable("Tvigle: no video on this page"))?
        }
    };
    let d = http.get_json(&format!("https://cloud.tvigle.ru/api/play/video/{id}/"), &[]).await?;
    let item = &d["playlist"]["items"][0];
    if item.is_null() {
        return Err(ExtractError::unavailable("Tvigle: no such video"));
    }
    let videos = item["videos"].as_object().filter(|o| !o.is_empty());
    if videos.is_none() {
        if let Some(msg) = jstr(item, &["errorMessage"]) {
            if item["isGeoBlocked"].as_bool() == Some(true) {
                return Err(ExtractError::new("GEO_BLOCKED", format!("Tvigle: {msg} (the video plays only in Russia)")));
            }
            return Err(ExtractError::unavailable(format!("Tvigle: {msg}")));
        }
    }
    let mut formats = Vec::new();
    for (vcodec, v) in videos.into_iter().flatten() {
        match vcodec.as_str() {
            "hls" => {
                if let Some(u) = v.as_str().filter(|u| u.starts_with("http")) {
                    formats.push(Format::hls("hls", u));
                }
            }
            "dash" => {
                if let Some(u) = v.as_str().filter(|u| u.starts_with("http")) {
                    formats.push(Format::dash("dash", u));
                }
            }
            _ => {
                for (fid, u) in v.as_object().into_iter().flatten() {
                    let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
                    if fid == "m3u8" {
                        continue;
                    }
                    let ext = crate::extract::util::url_ext(u).unwrap_or_else(|| "mp4".into());
                    let mut f = Format::http(&format!("{vcodec}-{fid}"), u, &ext);
                    f.vcodec = Some(vcodec.clone());
                    f.height = fid.trim_end_matches(['p', 'P']).parse().ok();
                    f.filesize = item["video_files_size"][vcodec][fid].as_u64();
                    formats.push(f);
                }
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Tvigle: no stream for this video"));
    }
    let _ = display;
    Ok(Extracted::Video(Media {
        title: jstr(item, &["title"]).unwrap_or(id.clone()),
        id,
        extractor: "Tvigle".into(),
        webpage_url: url.into(),
        description: jstr(item, &["description"]),
        thumbnail: jstr(item, &["thumbnail"]),
        duration: jnum(item, &["durationMilliseconds"]).map(|d| d / 1000.0),
        age_limit: jstr(item, &["ageRestrictions"]).and_then(|a| age_limit(&a)),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(ids("http://www.tvigle.ru/video/sokrat/"), Some((Some("sokrat".into()), None)));
        assert_eq!(ids("https://cloud.tvigle.ru/video/5267604/"), Some((None, Some("5267604".into()))));
        assert!(!matches("http://www.tvigle.ru/video/sokrat"));
    }
}
