//! Netzkino (`netzkino.de/details/<slug>`): free films for Germany. The page's Next.js data holds the film
//! (`CmsMovie`) and its MP4 path on the media host, which answers 403 outside Germany.

use super::common::{clean_html, next_data, re};
use crate::extract::util::{jnum, jstr, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const MEDIA_HOST: &str = "https://pmd.netzkino-seite.netzkino.de/";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?netzkino\.de/details/([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The first `CmsMovie` among the values of the page's query answers (`queries[].state.data.data.*`).
fn movie(nd: &Value) -> Option<&Value> {
    nd["props"]["__dehydratedState"]["queries"].as_array()?.iter().find_map(|q| {
        let d = &q["state"]["data"]["data"];
        if d["__typename"] == "CmsMovie" {
            return Some(d);
        }
        d.as_object()?.values().find(|v| v["__typename"] == "CmsMovie")
    })
}

fn names(v: &Value, path: &[&str]) -> Vec<String> {
    v[path[0]]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| jstr(n, &path[1..]))
        .map(|s| clean_html(&s))
        .filter(|s| !s.is_empty())
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let nd = next_data(&page).ok_or_else(|| ExtractError::parse("Netzkino: no page data"))?;
    let m = movie(&nd).ok_or_else(|| ExtractError::unavailable("Netzkino: no film on this page"))?;
    let drm = m["licenses"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|n| n["properties"].as_array().cloned().unwrap_or_default())
        .any(|p| p == "DRM");
    if drm {
        return Err(ExtractError::drm("Netzkino"));
    }
    let path = jstr(m, &["videoSource", "pmdUrl"]).ok_or_else(|| ExtractError::unavailable("Netzkino: this film has no stream"))?;
    let file = url_join(MEDIA_HOST, &path);
    // The media host refuses visitors outside Germany.
    if let Ok(r) = http.client().get(&file).header("User-Agent", &http.user_agent).header("Range", "bytes=0-0").send().await {
        if r.status().as_u16() == 403 {
            return Err(ExtractError::new("GEO_BLOCKED", "Netzkino: this film plays only in Germany"));
        }
    }
    Ok(Extracted::Video(Media {
        id: slug.clone(),
        title: jstr(m, &["originalTitle"]).map(|t| clean_html(&t)).or_else(|| jstr(m, &["title"])).unwrap_or(slug),
        extractor: "Netzkino".into(),
        webpage_url: url.into(),
        description: jstr(m, &["longSynopsis"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        duration: jnum(m, &["runtimeInSeconds"]),
        age_limit: jnum(m, &["fskRating"]).map(|a| a as u32),
        thumbnail: jstr(m, &["coverImage", "masterUrl"]),
        uploader: names(m, &["directors", "person", "name"]).into_iter().next(),
        tags: names(m, &["categories", "category", "title"]),
        formats: vec![Format::http("mp4", &file, "mp4")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_data() {
        assert_eq!(slug("https://www.netzkino.de/details/snow-beast").as_deref(), Some("snow-beast"));
        let nd = json!({"props": {"__dehydratedState": {"queries": [
            {"state": {"data": {"data": {"__typename": "Query"}}}},
            {"state": {"data": {"data": {"movie": {"__typename": "CmsMovie", "videoSource": {"pmdUrl": "Telepool_NK/Snow_Beast_3000000.mp4"}}}}}}
        ]}}});
        let m = movie(&nd).unwrap();
        assert_eq!(
            url_join(MEDIA_HOST, &jstr(m, &["videoSource", "pmdUrl"]).unwrap()),
            "https://pmd.netzkino-seite.netzkino.de/Telepool_NK/Snow_Beast_3000000.mp4"
        );
    }
}
