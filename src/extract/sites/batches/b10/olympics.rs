//! Olympics.com replays and videos (`olympics.com/<lang>/[paris-2024/]video[s]/<slug>`, `/replay/<slug>`,
//! `/original-series/episode/<slug>`), as yt-dlp's OlympicsReplayIE reads them: the Next.js page data names the HLS
//! link and a JWT, which Olympics' metering service turns into a tokenized link (older pages: meta tags and the legacy
//! `tokenGenerator`). Videos limited to some countries answer GEO_BLOCKED.

use super::common::next_data;
use crate::extract::util::{date_from_unix, json_ld, jstr, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn slug(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "olympics.com" {
        return None;
    }
    let p = path_parts(url);
    let mut s: Vec<&str> = p.iter().map(String::as_str).collect();
    let lang = s.first()?;
    if lang.len() != 2 || !lang.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    s.remove(0);
    if s.first() == Some(&"paris-2024") {
        s.remove(0);
    }
    let ok = |x: &str| !x.is_empty() && x.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-');
    match s.as_slice() {
        ["replay" | "video" | "videos", id, ..] if ok(id) => Some(id.to_string()),
        ["original-series", "episode", id, ..] if ok(id) => Some(id.to_string()),
        _ => None,
    }
}

/// The `currentVideo` record of the page's `videoPlaylist` item.
fn current_video(nd: &Value) -> Option<Value> {
    nd.pointer("/props/pageProps/page/items")?
        .as_array()?
        .iter()
        .filter(|i| i["name"] == "videoPlaylist")
        .find_map(|i| i.pointer("/data/currentVideo").filter(|v| v.is_object()).cloned())
}

/// The metering service's query for an HLS link: the link's own query pairs, the bare link, the service and the JWT.
fn metering_query(m3u8: &str, token: &str, live: bool) -> String {
    let Ok(u) = url::Url::parse(m3u8) else { return String::new() };
    let mut bare = u.clone();
    bare.set_query(None);
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in u.query_pairs() {
        q.append_pair(&k, &v);
    }
    q.append_pair("url", bare.as_str());
    q.append_pair("service-id", if live { "live" } else { "vod" });
    q.append_pair("user-auth", token);
    q.finish()
}

fn geo(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" || e.message.contains("georestricted") {
        ExtractError::new("GEO_BLOCKED", "Olympics: this video is not available in your country (try --proxy)")
    } else {
        e
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if let Some(v) = next_data(&html).as_ref().and_then(current_video) {
        if v["geoRestrictedVideo"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "Olympics: this video is not available in your country (try --proxy)"));
        }
        let live = jstr(&v, &["streamingStatus"]).as_deref() == Some("LIVE");
        let m3u8 = jstr(&v, &["videoUrl"])
            .filter(|u| u.starts_with("http"))
            .or_else(|| jstr(&v, &["streamUrl"]))
            .ok_or_else(|| ExtractError::unavailable("Olympics: no video link on this page"))?;
        let token = jstr(&v, &["jwtToken"]).unwrap_or_default();
        let t = http
            .get_json(&format!("https://metering.olympics.com/tokengenerator?{}", metering_query(&m3u8, &token, live)), &[])
            .await
            .map_err(geo)?;
        let signed = jstr(&t, &["data", "url"]).ok_or_else(|| ExtractError::parse("Olympics: the token service gave no link"))?;
        let ts = jstr(&v, &["contentDate"]).and_then(|d| unix_from_iso(&d));
        return Ok(Extracted::Video(Media {
            id: jstr(&v, &["videoID"]).unwrap_or(id.clone()),
            title: jstr(&v, &["title"]).unwrap_or(id),
            extractor: "OlympicsReplay".into(),
            webpage_url: final_url,
            description: meta(&html, &["og:description", "description"]),
            thumbnail: meta(&html, &["og:image"]),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            is_live: Some(live),
            formats: vec![Format::hls("hls", &signed)],
            ..Default::default()
        }));
    }
    // Older pages: meta tags and the legacy token generator.
    let m3u8 = meta(&html, &["video_url"]).ok_or_else(|| ExtractError::unavailable("Olympics: no video on this page"))?;
    let uuid = meta(&html, &["episode_uid"]).unwrap_or(id.clone());
    let t = http
        .get_json(&format!("https://olympics.com/tokenGenerator?url={}", crate::extract::util::enc(&m3u8)), &[])
        .await
        .map_err(geo)?;
    let signed = t.as_str().map(str::to_string).or_else(|| jstr(&t, &["url"])).ok_or_else(|| ExtractError::parse("Olympics: the token service gave no link"))?;
    let ld = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject").unwrap_or_default();
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: uuid,
        title: meta(&html, &["title", "og:title", "twitter:title"]).or_else(|| jstr(&ld, &["name"])).unwrap_or(id),
        extractor: "OlympicsReplay".into(),
        webpage_url: final_url,
        description: jstr(&ld, &["description"]),
        thumbnail: meta(&html, &["og:image"]),
        duration: jstr(&ld, &["duration"]).and_then(|d| crate::extract::util::parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::hls("hls", &signed)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(slug("https://olympics.com/fr/video/men-s-109kg-group-a-weightlifting-tokyo-2020-replays").as_deref(), Some("men-s-109kg-group-a-weightlifting-tokyo-2020-replays"));
        assert_eq!(slug("https://olympics.com/en/original-series/episode/b-boys-and-b-girls-take-the-spotlight-breaking-life-road-to-paris-2024").as_deref(), Some("b-boys-and-b-girls-take-the-spotlight-breaking-life-road-to-paris-2024"));
        assert_eq!(slug("https://olympics.com/en/paris-2024/videos/men-s-preliminaries-gbr-esp-ned-rsa-hockey-olympic-games-paris-2024").as_deref(), Some("men-s-preliminaries-gbr-esp-ned-rsa-hockey-olympic-games-paris-2024"));
        assert_eq!(slug("https://olympics.com/en/news/x"), None);
    }

    #[test]
    fn metering() {
        let q = metering_query("https://ott.olympics.com/v/master.m3u8?a=1", "jwt", false);
        assert_eq!(q, "a=1&url=https%3A%2F%2Fott.olympics.com%2Fv%2Fmaster.m3u8&service-id=vod&user-auth=jwt");
        let nd = serde_json::json!({"props": {"pageProps": {"page": {"items": [{"name": "x"}, {"name": "videoPlaylist", "data": {"currentVideo": {"videoID": "f6a"}}}]}}}});
        assert_eq!(current_video(&nd).unwrap()["videoID"], "f6a");
    }
}
