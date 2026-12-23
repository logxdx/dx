//! LNK (Lithuania): a video (`lnk.lt/<section>/<id>`) through the site's video-config API, with its HLS (and the
//! FairPlay-path HLS when it carries no DRM). An id the site no longer has answers with an empty 204.

use super::common::{captures, media};
use crate::extract::util::{date_from_iso, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

const VALID: &str = r"^https?://(?:www\.)?lnk\.lt/[^/]+/(\d+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, body) = http.get_text(&format!("https://lnk.lt/api/video/video-config/{id}"), &[("Accept", "application/json")]).await?;
    if body.trim().is_empty() {
        return Err(ExtractError::unavailable("LNK: no such video (removed or expired)"));
    }
    let d: serde_json::Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("LNK: not JSON ({e})")))?;
    let v = &d["videoInfo"];
    let mut formats = Vec::new();
    if let Some(u) = jstr(v, &["videoUrl"]) {
        formats.push(Format::hls("hls", &u));
    }
    let drm = v["drm"].as_bool() == Some(true) || jstr(v, &["drm"]).is_some_and(|s| s != "false");
    if let Some(u) = jstr(v, &["videoFairplayUrl"]).filter(|_| !drm) {
        formats.push(Format::hls("hls-fp", &u));
    }
    if formats.is_empty() {
        if drm {
            return Err(ExtractError::drm("LNK"));
        }
        if v["contentRestrict"].as_bool() == Some(true) || v["copyrightRestrict"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "LNK: this video plays only in Lithuania (try --proxy)"));
        }
        return Err(ExtractError::unavailable("LNK: this video has no stream (paid or not yet aired)"));
    }
    let mut m = media(&id, &jstr(v, &["title"]).unwrap_or_else(|| id.clone()), "Lnk", url, formats);
    m.description = jstr(v, &["description"]).or_else(|| jstr(v, &["htmlDescription"]));
    m.view_count = jnum(v, &["viewsCount"]).map(|n| n as u64);
    m.duration = jnum(v, &["duration"]);
    m.upload_date = jstr(v, &["airDate"]).and_then(|d| date_from_iso(&d));
    m.thumbnail = jstr(v, &["posterImage"]).map(|p| format!("https://lnk.lt/all-images/{p}"));
    m.channel = jstr(v, &["programTitle"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("https://lnk.lt/zinios/79791"));
        assert!(matches("https://lnk.lt/istorijos-trumpai/152546"));
        assert_eq!(captures(VALID, "https://www.lnk.lt/gyvunu-pasaulis/151549").unwrap()[1].as_deref(), Some("151549"));
        assert!(!matches("https://lnk.lt/zinios"));
        assert!(!matches("https://lnk.lt/saas"));
    }
}
