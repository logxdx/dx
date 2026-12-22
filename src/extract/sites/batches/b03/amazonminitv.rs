//! Amazon miniTV (`amazon.in/minitv/tp/<id>`, `amazonminitv:<id>`): the HLS/DASH from miniTV's playback API and the
//! title's details from its GraphQL API, with a guest session. miniTV is offered in India only; Amazon has since
//! folded it into Prime Video, whose titles are DRM-protected: a link that now redirects there answers
//! DRM_PROTECTED, and a miniTV API refusal from abroad GEO_BLOCKED.

use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{Chapter, ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};

const QUERY: &str = "query content($sessionIdToken: String!, $deviceLocale: String, $contentId: ID!, $contentType: ContentType!, $clientId: String) {
  content(applicationContextInput: {deviceLocale: $deviceLocale, sessionIdToken: $sessionIdToken, clientId: $clientId}, contentId: $contentId, contentType: $contentType) {
    contentId
    name
    ... on Episode { contentId vodType name images description { synopsis contentLengthInSeconds } publicReleaseDateUTC audioTracks seasonId seriesId seriesName seasonNumber episodeNumber timecode { endCreditsTime } }
    ... on MovieContent { contentId vodType name description { synopsis contentLengthInSeconds } images publicReleaseDateUTC audioTracks }
  }
}";

fn content_id(url: &str) -> Option<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:https?://(?:www\.)?amazon\.in/minitv/tp/|amazonminitv:(?:amzn1\.dv\.gti\.)?)([a-f0-9-]+)").unwrap())
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    content_id(url).is_some()
}

async fn moved_to_prime(http: &Http, id: &str) -> bool {
    let page = format!("https://www.amazon.in/minitv/tp/{id}");
    match http.probe(&page, &[]).await {
        Ok((final_url, _, _)) => final_url.contains("primevideo.com"),
        Err(_) => false,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = content_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let asin = format!("amzn1.dv.gti.{id}");
    // A guest session: the `session-id` cookie the miniTV home page sets.
    let (home, _, cookies) = http.get_with_cookies("https://www.amazon.in/minitv", &[]).await?;
    if home.contains("primevideo.com") && moved_to_prime(http, &id).await {
        return Err(ExtractError::new(
            "DRM_PROTECTED",
            "Amazon miniTV now plays on Prime Video, whose titles are DRM-protected, which dx doesn't download",
        ));
    }
    let session = cookies.iter().find_map(|c| c.strip_prefix("session-id=")).map(str::to_string).unwrap_or_default();
    let cookie_h = cookies.join("; ");
    let h = [("currentpageurl", "/"), ("currentplatform", "dWeb"), ("Cookie", cookie_h.as_str())];
    let prs = http
        .get_json(
            &format!("https://www.amazon.in/minitv/api/web/prs?deviceType=A1WMMUXPCUJL4N&contentId={asin}&clientId=ATVIN&deviceLocale=en_GB"),
            &h,
        )
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::new("GEO_BLOCKED", "Amazon miniTV is available in India only") } else { e })?;
    if let Some(e) = jstr(&prs, &["errors", "0", "message"]) {
        return Err(ExtractError::unavailable(format!("MiniTV said: {e}")));
    }
    let mut formats = Vec::new();
    for (ty, asset) in prs["playbackAssets"].as_object().into_iter().flatten() {
        let Some(m) = jstr(asset, &["manifestUrl"]) else { continue };
        match ty.as_str() {
            "hls" => formats.push(Format::hls("hls", &m)),
            "dash" => formats.push(Format::dash("dash", &m)),
            _ => {}
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Amazon miniTV: no playback assets for this title"));
    }
    let body = json!({
        "operationName": "content",
        "variables": {"contentId": asin, "contentType": "VOD", "sessionIdToken": session, "clientId": "ATVIN", "deviceLocale": "en_GB"},
        "query": QUERY,
    });
    let gql: Value = http.post_json("https://www.amazon.in/minitv/api/web/graphql", &body, &h).await.unwrap_or_default();
    let t = &gql["data"]["content"];
    let ts = jnum(t, &["publicReleaseDateUTC"]).map(|x| (x / 1000.0) as i64);
    let duration = jnum(t, &["description", "contentLengthInSeconds"]);
    let credits = jnum(t, &["timecode", "endCreditsTime"]).map(|x| x / 1000.0);
    let chapters = match (credits, duration) {
        (Some(c), Some(d)) if c < d => vec![Chapter { start_time: c, end_time: d, title: "End Credits".into() }],
        _ => Vec::new(),
    };
    Ok(Extracted::Video(Media {
        id: asin.clone(),
        title: jstr(t, &["name"]).unwrap_or(asin.clone()),
        extractor: "AmazonMiniTV".into(),
        webpage_url: format!("https://www.amazon.in/minitv/tp/{id}"),
        description: jstr(t, &["description", "synopsis"]),
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        playlist: jstr(t, &["seriesName"]),
        playlist_id: jstr(t, &["seriesId"]),
        playlist_index: jnum(t, &["episodeNumber"]).map(|n| n as usize),
        thumbnails: t["images"].as_object().into_iter().flatten().filter_map(|(_, u)| Some(Thumbnail { url: u.as_str()?.to_string(), ..Default::default() })).collect(),
        chapters,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(
            super::content_id("https://www.amazon.in/minitv/tp/75fe3a75-b8fe-4499-8100-5c9424344840?referrer=https%3A%2F%2Fwww.amazon.in%2Fminitv").as_deref(),
            Some("75fe3a75-b8fe-4499-8100-5c9424344840")
        );
        assert_eq!(super::content_id("amazonminitv:amzn1.dv.gti.280d2564-584f-452f-9c98-7baf906e01ab").as_deref(), Some("280d2564-584f-452f-9c98-7baf906e01ab"));
        assert_eq!(super::content_id("https://www.amazon.in/minitv"), None);
    }
}
