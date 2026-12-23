//! OnDemandChina episodes (yt-dlp's OnDemandChinaEpisode): `ondemandchina.com/<lang>/watch/<program>/ep-<n>`. The
//! episode's id and details come from ODK Media's GraphQL API, its streams from the playback API
//! (`odkmedia.io/odc/api/v2/playback/<id>/`), which explains a refusal (a region block) in a JSON `detail`.

use super::common::{meta_any, rx};
use crate::extract::util::{html_title, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

const QUERY: &str = r#"
        query Episode($programSlug: String!, $episodeNumber: Int!) {
            episode(
                programSlug: $programSlug
                episodeNumber: $episodeNumber
                kind: "series"
                part: null
            ) {
                id
                title
                titleEn
                titleKo
                titleZhHans
                titleZhHant
                synopsis
                synopsisEn
                synopsisKo
                synopsisZhHans
                synopsisZhHant
                videoDuration
                images {
                    thumbnail
                }
            }
        }"#;

fn parse(url: &str) -> Option<(String, String, u32)> {
    let c = rx(r"^https?://www\.ondemandchina\.com/\w+/watch/([\w-]+)/(ep-(\d+))").captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c[3].parse().ok()?))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn first_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| jstr(v, &[k]).filter(|s| !s.trim().is_empty()))
}

fn hls_links(source: &Value) -> Vec<String> {
    source["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["type"].as_str() == Some("hls"))
        .filter_map(|s| s["url"].as_str().map(str::to_string))
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (program, display_id, ep) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let html = http.get_text(url, &[]).await.map(|(_, b)| b).unwrap_or_default();
    let body = json!({"operationName": "Episode", "query": QUERY, "variables": {"programSlug": program, "episodeNumber": ep}});
    let gql = http.post_json("https://odc-graphql.odkmedia.io/graphql", &body, &[]).await?;
    let info = &gql["data"]["episode"];
    let Some(vid) = info["id"].as_i64().map(|i| i.to_string()).or_else(|| jstr(info, &["id"])) else {
        let msg = jstr(&gql, &["errors", "0", "message"]).unwrap_or_else(|| "no such episode".into());
        return Err(ExtractError::new("NOT_FOUND", format!("OnDemandChina: {msg}")));
    };
    let (status, src) = http
        .get_json_status(&format!("https://odkmedia.io/odc/api/v2/playback/{vid}/"), &[("Authorization", ""), ("service-name", "odc")])
        .await?;
    if status >= 400 {
        let detail = jstr(&src, &["detail"]).unwrap_or_else(|| format!("playback API answered {status}"));
        return Err(if status == 404 {
            ExtractError::new("NOT_FOUND", format!("OnDemandChina: {detail}"))
        } else {
            ExtractError::new("GEO_BLOCKED", format!("OnDemandChina: {detail}"))
        });
    }
    let links = hls_links(&src);
    if links.is_empty() {
        return Err(ExtractError::unavailable("OnDemandChina: no HLS stream for this episode"));
    }
    let formats = links.iter().enumerate().map(|(i, u)| Format::hls(if i == 0 { "hls" } else { "hls-2" }, u)).collect();
    let tags = meta_any(&html, &["keywords"]).map(|k| k.split(", ").map(str::to_string).collect()).unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: vid,
        title: first_str(info, &["title", "titleEn"])
            .or_else(|| meta_any(&html, &["og:title", "twitter:title"]))
            .or_else(|| html_title(&html))
            .unwrap_or(display_id),
        extractor: "OnDemandChinaEpisode".into(),
        webpage_url: url.into(),
        duration: jnum(info, &["videoDuration"]).map(|d| d / 1000.0),
        thumbnail: jstr(info, &["images", "thumbnail"]).or_else(|| meta_any(&html, &["og:image", "twitter:image"])),
        description: first_str(info, &["synopsisEn", "synopsisKo", "synopsisZhHans", "synopsisZhHant", "synopsis"])
            .or_else(|| meta_any(&html, &["og:description", "twitter:description", "description"])),
        tags,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_sources() {
        assert_eq!(parse("https://www.ondemandchina.com/en/watch/together-against-covid-19/ep-1"), Some(("together-against-covid-19".into(), "ep-1".into(), 1)));
        assert!(!matches("https://www.ondemandchina.com/en/watch/together-against-covid-19"));
        let s = json!({"sources": [{"type": "hls", "url": "https://a/m.m3u8"}, {"type": "dash", "url": "https://a/m.mpd"}]});
        assert_eq!(hls_links(&s), vec!["https://a/m.m3u8"]);
        assert_eq!(first_str(&json!({"title": "", "titleEn": "EP 1 The Calling"}), &["title", "titleEn"]).as_deref(), Some("EP 1 The Calling"));
    }
}
