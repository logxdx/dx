//! MediaWorks NZ (Rova, The Edge, George FM, ...) videos: `vodupload-api.mediaworks.nz/library/asset/published/<id>`,
//! the asset API that pages embed (`Player-Attributes-JWID` blocks, see [`embed_urls`]): an HLS stream plus, for
//! some, an audio-only HLS stream.

use super::common::{hls_audio, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use std::sync::OnceLock;

const BASE: &str = "https://vodupload-api.mediaworks.nz/library/asset/published/";

fn asset_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://vodupload-api\.mediaworks\.nz/library/asset/published/([A-Za-z0-9-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    asset_id(url).is_some()
}

/// The asset API links of the players a page embeds (for a page-embed scan).
#[allow(dead_code)]
pub fn embed_urls(page: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(
        &RE,
        r#"<div\s+id=["']Player-Attributes-JWID[^>]+\bdata-request-url=["']https?://vodupload-api\.mediaworks\.nz/library/asset/published/["'][^>]+\bdata-asset-id=["']([A-Za-z0-9-]+)["']"#,
    )
    .captures_iter(page)
    .map(|c| format!("{BASE}{}", &c[1]))
    .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = asset_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("{BASE}{id}"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("MediaWorks: no such asset"),
        _ => e,
    })?;
    let a = &d["asset"];
    if jstr(a, &["drm"]).is_some_and(|x| x != "NonDRM") {
        return Err(ExtractError::drm("MediaWorks"));
    }
    let stream = jstr(a, &["streamingUrl"]).ok_or_else(|| ExtractError::unavailable("MediaWorks: this asset has no stream"))?;
    let mut formats = vec![Format::hls("hls", &stream)];
    if let Some(audio) = jstr(a, &["palyoutPathAudio"]).or_else(|| jstr(a, &["playoutpathaudio"])) {
        formats.push(hls_audio("hls-audio", &audio, "aac"));
    }
    let ts = jstr(a, &["dateadded"]).and_then(|t| unix_from_iso(&t));
    let thumbnails: Vec<Thumbnail> = a["thumbnails"].as_array().into_iter().flatten().filter_map(|t| Some(Thumbnail { url: t.as_str()?.to_string(), width: None, height: None })).collect();
    Ok(Extracted::Video(Media {
        title: jstr(a, &["title"]).unwrap_or(id.clone()),
        id,
        extractor: "MediaWorksNZVOD".into(),
        webpage_url: url.into(),
        description: jstr(a, &["description"]),
        duration: jnum(a, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(a, &["brand"]),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(asset_id("https://vodupload-api.mediaworks.nz/library/asset/published/VID00359").as_deref(), Some("VID00359"));
        let page = r#"<div id="Player-Attributes-JWID" data-request-url="https://vodupload-api.mediaworks.nz/library/asset/published/" data-asset-id="VID02494">"#;
        assert_eq!(embed_urls(page), vec![format!("{BASE}VID02494")]);
    }
}
