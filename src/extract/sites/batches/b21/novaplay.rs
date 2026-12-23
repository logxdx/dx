//! Nova Play (Bulgaria): a video (`play.nova.bg/video/<show>/<season>/<slug>/<id>`), its HLS stream from the FITE
//! API with the site's anonymous client token. The site answers only Bulgarian addresses: elsewhere GEO_BLOCKED.

use super::common::search;
use crate::extract::util::{date_from_unix, jnum, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://play\.nova\.bg/video/[^?#]+/(\d+)").ok()?.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn geo(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_FORBIDDEN" {
        ExtractError::new("GEO_BLOCKED", "Nova Play: this site plays only in Bulgaria (try --proxy)")
    } else {
        e
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(geo)?;
    let token = http.get_json("https://play.nova.bg/api/client", &[]).await.map_err(geo)?;
    let token = jstr(&token, &["accessToken"]).ok_or_else(|| ExtractError::parse("Nova Play: no access token"))?;
    let nd: Value = search(&page, &[r#"(?s)<script[^>]+id="__NEXT_DATA__"[^>]*>(.*?)</script>"#])
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(|| ExtractError::parse("Nova Play: no page data"))?;
    let v = &nd["props"]["pageProps"]["video"];
    let auth = format!("Bearer {token}");
    let streams = http
        .get_json(
            &format!("https://nbg-api.fite.tv/api/v2/videos/{id}/streams"),
            &[("x-flipps-user-agent", "Flipps/75/9.7"), ("x-flipps-version", "2022-05-17"), ("Authorization", &auth)],
        )
        .await
        .map_err(geo)?;
    let m3u8 = jstr(&streams, &["0", "links", "play", "href"]).ok_or_else(|| ExtractError::unavailable("Nova Play: no stream for this video"))?;
    let ts = jstr(v, &["published_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "NovaPlay".into(),
        webpage_url: url.into(),
        description: meta(&page, &["og:description"]),
        thumbnail: meta(&page, &["og:image"]),
        duration: jstr(v, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(v, &["view_count"]).map(|n| n as u64),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://play.nova.bg/video/ochakvaite/season-0/ochakvaite-2022-07-22-sybudi-se-sat/606627").as_deref(), Some("606627"));
        assert!(!matches("https://play.nova.bg/shows"));
    }
}
