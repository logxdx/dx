//! TV5 Unis (now TV5+; `tv5unis.ca/videos/<show>[/saisons/<n>/episodes/<n>]` and `tv5unis.ca/videos/<show>/<id>`):
//! the GraphQL API gives the product's metadata and its HLS (Uplynk). Most programs play only in Canada: the API's
//! restriction code 1001 is answered with GEO_BLOCKED.

use super::common::{media, rx};
use crate::extract::util::{enc, jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const FIELDS: &str = "title summary tags duration seasonNumber episodeNumber collection { title } rating { name } \
videoElement { __typename ... on Video { mediaId encodings { hls { url } } } ... on RestrictedVideo { code reason } }";

#[derive(Debug, PartialEq)]
enum Kind {
    /// `videos/<anything>/<numeric id>` (TV5UnisVideo).
    Product(String),
    /// `videos/<slug>[/saisons/<s>/episodes/<e>]` (TV5Unis).
    Slug(String, Option<(String, String)>),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://(?:www\.)?tv5(?:unis|plus)\.ca/videos/[^/?#]+/(\d+)(?:[/?#]|$)").captures(url) {
        return Some(Kind::Product(c[1].to_string()));
    }
    let c = rx(r"^https?://(?:www\.)?tv5(?:unis|plus)\.ca/videos/([^/?#]+)(?:/saisons/(\d+)/episodes/(\d+))?/?(?:[?#&]|$)").captures(url)?;
    let se = c.get(2).map(|s| (s.as_str().to_string(), c[3].to_string()));
    Some(Kind::Slug(c[1].to_string(), se))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn query(k: &Kind) -> (String, &'static str) {
    match k {
        Kind::Product(id) => (format!("{{ productById(id: {id}) {{ {FIELDS} }} }}"), "productById"),
        Kind::Slug(slug, se) => {
            let mut args = format!("rootProductSlug: \"{slug}\"");
            if let Some((s, e)) = se {
                args.push_str(&format!(", seasonNumber: {s}, episodeNumber: {e}"));
            }
            (format!("{{ productByRootProductSlug({args}) {{ {FIELDS} }} }}"), "productByRootProductSlug")
        }
    }
}

fn restriction(video: &Value) -> Option<ExtractError> {
    if video["__typename"].as_str() != Some("RestrictedVideo") {
        return None;
    }
    let code = video["code"].as_i64();
    if code == Some(1001) {
        return Some(ExtractError::new("GEO_BLOCKED", "TV5 Unis: this video is only available in Canada"));
    }
    let reason = jstr(video, &["reason"]).map(|r| format!(": {}", r.trim_end_matches('.'))).unwrap_or_default();
    Some(ExtractError::unavailable(format!(
        "TV5 Unis: this video is restricted{}{reason}",
        code.map(|c| format!(", error code {c}")).unwrap_or_default()
    )))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (q, name) = query(&k);
    let d = http.get_json(&format!("https://api.tv5unis.ca/graphql?query={}", enc(&q)), &[]).await?;
    let product = &d["data"][name];
    if product.is_null() {
        return Err(ExtractError::unavailable("TV5 Unis: no such video"));
    }
    let video = &product["videoElement"];
    if video.is_null() {
        return Err(ExtractError::unavailable("TV5 Unis: this content is no longer available"));
    }
    if let Some(e) = restriction(video) {
        return Err(e);
    }
    let media_id = jstr(video, &["mediaId"]).ok_or_else(|| ExtractError::parse("TV5 Unis: no media id"))?;
    let hls = jstr(video, &["encodings", "hls", "url"]).ok_or_else(|| ExtractError::unavailable("TV5 Unis: no stream"))?;
    let title = jstr(product, &["title"]).unwrap_or_else(|| media_id.clone());
    let mut m = media(if matches!(k, Kind::Product(_)) { "tv5unis:video" } else { "tv5unis" }, &media_id, &title, url);
    m.formats = vec![Format::hls("hls", &hls)];
    m.description = jstr(product, &["summary"]);
    m.duration = ju64(product, &["duration"]).map(|d| d as f64);
    m.tags = product["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
    m.channel = jstr(product, &["collection", "title"]);
    m.age_limit = jstr(product, &["rating", "name"]).and_then(|r| {
        let r = r.to_ascii_uppercase();
        if r == "G" || r == "TOUS" {
            Some(0)
        } else {
            r.trim_end_matches('+').parse().ok()
        }
    });
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_queries() {
        assert_eq!(kind("https://www.tv5unis.ca/videos/bande-annonces/144041"), Some(Kind::Product("144041".into())));
        assert_eq!(kind("https://www.tv5unis.ca/videos/watatatow/saisons/11/episodes/1"), Some(Kind::Slug("watatatow".into(), Some(("11".into(), "1".into())))));
        assert_eq!(kind("https://www.tv5unis.ca/videos/boite-a-savon"), Some(Kind::Slug("boite-a-savon".into(), None)));
        assert!(kind("https://www.tv5unis.ca/").is_none());
        let (q, n) = query(&Kind::Slug("w".into(), Some(("11".into(), "1".into()))));
        assert_eq!(n, "productByRootProductSlug");
        assert!(q.contains(r#"rootProductSlug: "w", seasonNumber: 11, episodeNumber: 1"#));
        assert_eq!(restriction(&json!({"__typename": "RestrictedVideo", "code": 1001})).unwrap().code, "GEO_BLOCKED");
        assert!(restriction(&json!({"__typename": "Video"})).is_none());
    }
}
