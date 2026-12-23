//! CloudyCDN / Backscreen player embeds (yt-dlp's CloudyCDN): `embed.cloudycdn.services/<site>/media/<id>` and
//! `embed.backscreen.com/<site>/media/<id>`. The player API (`player.<domain>/player/<site>/media/<id>/`, a form POST)
//! names the HLS sources, the poster, the duration and the upload date.

use super::common::{post_status, re, status_error};
use crate::extract::util::{date_from_unix, enc, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "CloudyCDN";

/// (domain, site id, media id).
fn parts(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^(?:https?:)?//embed\.(cloudycdn\.services|backscreen\.com)/([^/?#]+)/media/([\w-]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn hls_sources(data: &Value) -> Vec<String> {
    data["source"]["sources"].as_array().into_iter().flatten().filter_map(|s| jstr(s, &["src"])).filter(|u| u.starts_with("http")).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (domain, site, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
    let body = format!("version=6.4.0&referer={}", enc(&page));
    let (status, text) = post_status(http, &format!("https://player.{domain}/player/{site}/media/{id}/"), body, "application/x-www-form-urlencoded", &[]).await?;
    let data: Value = serde_json::from_str(&text).unwrap_or_default();
    if let Some(err) = jstr(&data, &["error"]) {
        return Err(ExtractError::unavailable(format!("{SITE}: {err}")));
    }
    if !(200..300).contains(&status) {
        return Err(status_error(SITE, "the player API", status));
    }
    let formats: Vec<Format> = hls_sources(&data).iter().enumerate().map(|(i, u)| Format::hls(if i == 0 { "hls" } else { "hls-alt" }, u)).collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("{SITE}: no stream for this media")));
    }
    let ts = jstr(&data, &["upload_date"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        title: jstr(&data, &["name"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "CloudyCDN".into(),
        webpage_url: page,
        duration: jnum(&data, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&data, &["source", "poster"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_answer() {
        assert_eq!(
            parts("https://embed.cloudycdn.services/ltv/media/46k_d23-6000-105?"),
            Some(("cloudycdn.services".into(), "ltv".into(), "46k_d23-6000-105".into()))
        );
        assert_eq!(parts("https://embed.backscreen.com/ltv/media/32j_z25-0600-127?").map(|p| p.0), Some("backscreen.com".into()));
        assert_eq!(parts("//embed.cloudycdn.services/izm/media/26e_lv-8-5-1").map(|p| p.2), Some("26e_lv-8-5-1".into()));
        assert!(!matches("https://player.cloudycdn.services/player/ltv/media/x/"));
        let d = serde_json::json!({"name":"LV-8-5-1","duration":1205,"upload_date":"2022-11-30T00:12:47+00:00",
            "source":{"sources":[{"src":"https://izm2120.bstrm.net/store/_definst_/x.smil/playlist.m3u8","type":"application/x-mpegURL"}],"poster":"https://store.bstrm.net/p.jpg"}});
        assert_eq!(hls_sources(&d), vec!["https://izm2120.bstrm.net/store/_definst_/x.smil/playlist.m3u8".to_string()]);
        assert_eq!(unix_from_iso("2022-11-30T00:12:47+00:00"), Some(1669767167));
    }
}
