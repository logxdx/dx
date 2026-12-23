//! USA Network (`usanetwork.com/<show>/video[s]/<slug>/<id>`, `/movie[s]/...`), yt-dlp's `USANetworkIE` (NBC's code):
//! NBC's GraphQL API (`friendship.nbc.co`, the page's `PRELOAD` state when it has nothing) names the mpx release,
//! played through batch 04's ThePlatform helpers. Provider-locked videos answer LOGIN_REQUIRED (no Adobe Pass);
//! outside the US, GEO_BLOCKED.
//!
//! Since late 2025 usanetwork.com runs on another video platform whose pages carry no NBC player data; those pages
//! answer VIDEO_UNAVAILABLE with that reason.

use super::common::re;
use crate::extract::sites::batches::b04::theplatform::{nbcu_hls, parse_preview, preview};
use crate::extract::util::{date_from_unix, enc, json_after, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const QUERY: &str = "query bonanzaPage($app: NBCUBrands! = nbc $name: String! $oneApp: Boolean $platform: SupportedPlatforms! = web \
$type: EntityPageType! = VIDEO $userId: String!) { bonanzaPage(app: $app name: $name oneApp: $oneApp platform: $platform \
type: $type userId: $userId) { metadata { ... on VideoPageData { description episodeNumber keywords locked mpxAccountId mpxGuid \
rating resourceId seasonNumber secondaryTitle seriesShortTitle } } } }";

fn parts(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?(://(?:www\.)?usanetwork\.com/(?:[^/]+/videos?|movies?)/(?:[^/]+/)?(\d+))")
        .captures(url)
        .map(|c| (format!("http{}", &c[1]), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// The video metadata in a page's `PRELOAD` state for `path`.
fn preload_metadata(html: &str, path: &str) -> Option<Value> {
    let state = json_after(html, "PRELOAD=").or_else(|| json_after(html, "PRELOAD ="))?;
    Some(state["pages"][path]["base"]["metadata"].clone()).filter(|v| v.is_object())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (permalink, _) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let permalink = permalink.replace("%27", "'");
    let vars = json!({"name": permalink, "oneApp": true, "userId": "0"}).to_string();
    let api = format!("https://friendship.nbc.co/v2/graphql?query={}&variables={}", enc(QUERY), enc(&vars));
    let mut data = match http.get_json(&api, &[]).await {
        Ok(v) => v["data"]["bonanzaPage"]["metadata"].clone(),
        Err(_) => Value::Null,
    };
    if jstr(&data, &["mpxGuid"]).is_none() {
        let (_, html) = http.get_text(url, &[]).await?;
        let path = url.split_once("://").map(|(_, r)| r).and_then(|r| r.find('/').map(|i| &r[i..])).unwrap_or("/");
        let path = path.split(['?', '#']).next().unwrap_or(path);
        data = preload_metadata(&html, path).ok_or_else(|| {
            ExtractError::unavailable("USA Network: this page has no NBC player data (the site moved to a video platform dx doesn't read)")
        })?;
    }
    let guid = jstr(&data, &["mpxGuid"]).ok_or_else(|| ExtractError::parse("USA Network: no mpx id"))?;
    let account = jstr(&data, &["mpxAccountId"]).ok_or_else(|| ExtractError::parse("USA Network: no mpx account"))?;
    if data["locked"].as_bool() == Some(true) {
        return Err(ExtractError::login("USA Network: this video needs a TV provider sign-in, which dx doesn't do"));
    }
    let path = format!("NnzsPC/media/guid/{account}/{guid}");
    let (hls, _) = nbcu_hls(http, "USA Network", &path, "").await?;
    let p = parse_preview(&preview(http, &path).await);
    let mut tags = p.tags.clone();
    for k in data["keywords"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !tags.iter().any(|t| t == k) {
            tags.push(k.to_string());
        }
    }
    Ok(Extracted::Video(Media {
        title: p.title.or_else(|| jstr(&data, &["secondaryTitle"])).unwrap_or_else(|| guid.clone()),
        id: guid,
        extractor: "USANetwork".into(),
        webpage_url: url.to_string(),
        description: jstr(&data, &["description"]).filter(|d| !d.is_empty()).or(p.description),
        duration: p.duration,
        timestamp: p.timestamp,
        upload_date: p.timestamp.map(date_from_unix),
        uploader: p.uploader,
        channel: jstr(&data, &["seriesShortTitle"]),
        age_limit: p.age_limit,
        tags,
        thumbnail: p.thumbnails.first().map(|t| t.url.clone()),
        thumbnails: p.thumbnails,
        subtitles: p.subtitles,
        chapters: p.chapters,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let (perma, id) = parts("https://www.usanetwork.com/peacock-trailers/video/intelligence-trailer/4185302").unwrap();
        assert_eq!(perma, "http://www.usanetwork.com/peacock-trailers/video/intelligence-trailer/4185302");
        assert_eq!(id, "4185302");
        assert!(matches("https://www.usanetwork.com/movies/some-film/123456"));
        assert!(!matches("https://www.usanetwork.com/peacock-trailers"));
        let h = r#"<script>PRELOAD={"pages":{"/a/video/b/1":{"base":{"metadata":{"mpxGuid":"g","mpxAccountId":"2"}}}}}</script>"#;
        assert_eq!(preload_metadata(h, "/a/video/b/1").unwrap()["mpxGuid"], "g");
    }
}
