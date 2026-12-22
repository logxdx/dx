//! Uplynk / Edgecast VOD (`content.uplynk.com/<asset>.m3u8`, `content.uplynk.com/ext/<owner>/<external id>.m3u8`,
//! and the `preplay` JSON links players use): the asset's HLS manifest and its `assetinfo` metadata. Manifests whose
//! segments need a playback session (`pbs=`) carried on every request are not supported.

use crate::extract::util::{host, jnum, jstr, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    asset_path(url).is_some()
}

/// `<32 hex>` or `ext/<owner>/<external id>`, as in the asset's links.
fn asset_path(url: &str) -> Option<String> {
    let h = host(url);
    if !(h == "uplynk.com" || h.ends_with(".uplynk.com")) {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^https?://[\w.-]+/(?:preplay2?/)?(ext/[0-9a-f]{32}/[^/?&#]+|[0-9a-f]{32})\.(?:m3u8|json)").unwrap()
    });
    re.captures(url).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    let path = asset_path(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    if crate::extract::util::query_param(&url, "pbs").is_some() {
        return Err(ExtractError::new(
            "UNSUPPORTED_URL",
            "Uplynk: this link is tied to a playback session that every segment request must name, which dx's HLS downloader doesn't do",
        ));
    }
    let asset = http.get_json(&format!("https://content.uplynk.com/player/assetinfo/{path}.json"), &[]).await?;
    if asset.get("error").and_then(|e| e.as_i64()) == Some(1) {
        return Err(ExtractError::unavailable(format!("Uplynk: {}", jstr(&asset, &["msg"]).unwrap_or_else(|| "no such asset".into()))));
    }
    let id = jstr(&asset, &["asset"]).unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_string());
    let thumb = jstr(&asset, &["default_poster_url"]);
    let mut headers = BTreeMap::new();
    if let Some(r) = &embedder {
        headers.insert("Referer".to_string(), r.clone());
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&asset, &["desc"]).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone()),
        extractor: "uplynk".into(),
        webpage_url: format!("https://content.uplynk.com/{path}.m3u8"),
        uploader_id: jstr(&asset, &["owner"]),
        duration: jnum(&asset, &["duration"]),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats: vec![Format::hls("hls", &format!("https://content.uplynk.com/{path}.m3u8"))],
        http_headers: headers,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_paths() {
        let a = "e89eaf2ce9054aa89d92ddb2d817a52e";
        assert_eq!(asset_path(&format!("http://content.uplynk.com/{a}.m3u8")).as_deref(), Some(a));
        assert_eq!(
            asset_path(&format!("https://content.uplynk.com/preplay/ext/{a}/abc-123.json?v=2")).as_deref(),
            Some(format!("ext/{a}/abc-123").as_str())
        );
        assert_eq!(asset_path("https://www.uplynk.com/"), None);
    }
}
