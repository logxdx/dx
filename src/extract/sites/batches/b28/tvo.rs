//! TVO (`tvo.org/video/<slug>`, `/video/documentaries/<slug>`): the site's GraphQL API names the video's Brightcove
//! id (of TVO's account), played by dx's Brightcove extractor; most videos play only in Canada (GEO_BLOCKED).

use super::common::{brightcove_link, brightcove_media, clean_html, re, set_time};
use crate::extract::util::{jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://hmy0rc1bo2.execute-api.ca-central-1.amazonaws.com/graphql";
const QUERY: &str = "query getVideo($slug: String) { getTVOOrgVideo(slug: $slug) { contentCategory description length \
program { nodeUrl title } programOrder publishedAt season tags thumbnail title videoSource { brightcoveRefId } } }";

/// The page path (`/video/...`) the API is asked with.
fn slug_path(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?tvo\.org(/video(?:/documentaries)?/[\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug_path(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let path = slug_path(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = json!({"operationName": "getVideo", "variables": {"slug": path}, "query": QUERY});
    let r = http.post_json(API, &body, &[]).await?;
    let v = &r["data"]["getTVOOrgVideo"];
    if !v.is_object() {
        return Err(ExtractError::unavailable("TVO: video not found"));
    }
    let bc = jstr(v, &["videoSource", "brightcoveRefId"]).ok_or_else(|| ExtractError::unavailable("TVO: this video has no stream"))?;
    let mut m = brightcove_media(http, &brightcove_link("18140038001", "default", &bc)).await?;
    m.webpage_url = url.to_string();
    m.extractor = "TVO".into();
    if let Some(t) = jstr(v, &["title"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty()) {
        m.title = t;
    }
    m.description = jstr(v, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()).or(m.description);
    m.duration = m.duration.or_else(|| jstr(v, &["length"]).and_then(|l| parse_duration(&l)));
    m.thumbnail = m.thumbnail.or_else(|| jstr(v, &["thumbnail"]));
    m.channel = jstr(v, &["program", "title"]).map(|t| clean_html(&t));
    m.tags.extend(v["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string));
    if m.timestamp.is_none() {
        set_time(&mut m, jstr(v, &["publishedAt"]).and_then(|p| unix_from_iso(&p)));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(slug_path("https://www.tvo.org/video/how-can-ontario-survive-the-trade-war").as_deref(), Some("/video/how-can-ontario-survive-the-trade-war"));
        assert_eq!(slug_path("https://www.tvo.org/video/documentaries/the-pitch/").as_deref(), Some("/video/documentaries/the-pitch"));
        assert!(!matches("https://www.tvo.org/programs/the-pitch"));
    }
}
