//! Red Bull TV: product ids (`redbull.tv/video/AP-...`, `redbull.com/<locale>/(videos|films|episodes|live)/AP-...`)
//! through `api.redbull.tv` (a session token, the product's metadata, and the HLS playlist `dms.redbull.tv` signs with
//! that token); content ids (`redbull.com/embed/rrn:content:...`, `redbull.com/<locale>/tv/video/rrn:content:...`) and
//! slug pages (`redbull.com/<locale>/videos/<slug>`), which name a product through Red Bull's GraphQL APIs first.
//! redbull.com's Akamai firewall refuses some clients ("Access Denied"): answered BLOCKED.

use crate::extract::util::{enc, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Kind {
    /// An `AP-...` product id.
    Product(String),
    /// A full `rrn:content:<type>:<uuid>:<lang>-<REGION>` id.
    Embed(String),
    /// (region, lang, type, slug) of a slug page.
    Slug(String, String, String, String),
}

fn is_rrn(s: &str) -> bool {
    let p: Vec<&str> = s.split(':').collect();
    p.len() >= 4 && p[0] == "rrn" && p[1] == "content" && p[3].len() == 36 && p[3].chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// `<region>-<lang>` locale segments (`int-en`, `us-en`).
fn locale(seg: &str) -> Option<(String, String)> {
    let (r, l) = seg.split_once('-')?;
    ((2..=3).contains(&r.len()) && l.len() == 2 && r.chars().chain(l.chars()).all(|c| c.is_ascii_lowercase())).then(|| (r.to_string(), l.to_string()))
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let ap = |x: &str| (x.starts_with("AP-") && x.len() > 3 && x[3..].chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then(|| Kind::Product(x.to_string()));
    match h.as_str() {
        "redbull.tv" => match s.as_slice() {
            ["video" | "videos" | "live" | "films" | "episodes", id, ..] => ap(id),
            ["events", _, "video" | "videos" | "live" | "films" | "episodes", id, ..] => ap(id),
            _ => None,
        },
        "redbull.com" => {
            if let ["embed", id] = s.as_slice() {
                let lang = id.rsplit(':').next()?;
                return (is_rrn(id) && lang.len() >= 5 && lang.contains('-')).then(|| Kind::Embed(id.to_string()));
            }
            // Product links, with optional locale, `tv` and `events/<id>` segments.
            let mut rest: &[&str] = &s;
            let loc = rest.first().and_then(|x| locale(x));
            if loc.is_some() {
                rest = &rest[1..];
            }
            if rest.first() == Some(&"tv") {
                rest = &rest[1..];
                if let (Some((region, lang)), ["video" | "live" | "film", id, ..]) = (&loc, rest) {
                    if is_rrn(id) {
                        return Some(Kind::Embed(format!("{id}:{lang}-{}", region.to_uppercase())));
                    }
                }
            }
            if rest.first() == Some(&"events") && rest.len() > 2 {
                rest = &rest[2..];
            }
            match rest {
                ["video" | "videos" | "live" | "films" | "episodes", id, ..] if id.starts_with("AP-") => ap(id),
                [t @ ("episodes" | "films" | "videos" | "recap-videos" | "trailer-videos" | "live"), slug, ..] if !slug.starts_with("rrn:content:") => {
                    let (region, lang) = loc?;
                    Some(Kind::Slug(region, lang, t.to_string(), slug.to_string()))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The GraphQL locale chain yt-dlp builds (`en-GB>en-INT`, with Latin America's `LAT` fallback).
fn locale_chain(region: &str, lang: &str) -> String {
    let mut regions = vec![region.to_uppercase()];
    if region != "int" {
        if ["ar", "bo", "car", "cl", "co", "mx", "pe"].contains(&region) {
            regions.push("LAT".into());
        }
        if ["de", "en", "es", "fr"].contains(&lang) {
            regions.push("INT".into());
        }
    }
    regions.iter().map(|r| format!("{lang}-{r}")).collect::<Vec<_>>().join(">")
}

/// GET JSON from redbull.com, telling its firewall's refusal apart.
async fn rb_json(http: &Http, url: &str, headers: &[(&str, &str)]) -> Result<Value> {
    let mut req = http.client().get(url).header("User-Agent", &http.user_agent);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let r = req.send().await.map_err(|e| ExtractError::new("NETWORK", format!("Red Bull: {e}")))?;
    let status = r.status().as_u16();
    let body = r.text().await.unwrap_or_default();
    if status == 403 && body.contains("Access Denied") {
        return Err(ExtractError::blocked(&host(url)));
    }
    serde_json::from_str(&body).map_err(|_| ExtractError::new("HTTP_STATUS", format!("Red Bull: {url} answered {status}")))
}

/// The product id behind an `rrn:content:...` id.
async fn asset_of(http: &Http, rrn: &str) -> Result<String> {
    let frag = |t: &str| format!("... on {t} {{\n      videoEssence {{\n        attributes\n      }}\n    }}");
    let q = format!("{{\n  resource(id: \"{rrn}\", enforceGeoBlocking: false) {{\n    {}\n    {}\n  }}\n}}", frag("LiveVideo"), frag("VideoResource"));
    let d = rb_json(
        http,
        &format!("https://edge-graphql.crepo-production.redbullaws.com/v1/graphql?query={}", enc(&q)),
        &[("Accept", "application/json"), ("API-KEY", "e90a1ff11335423998b100c929ecc866")],
    )
    .await?;
    jstr(&d, &["data", "resource", "videoEssence", "attributes", "assetId"]).ok_or_else(|| ExtractError::unavailable("Red Bull: no video for this content id"))
}

async fn product(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let session = http.get_json("https://api.redbull.tv/v3/session?category=personal_computer&os_family=http", &[]).await?;
    if jstr(&session, &["code"]).as_deref() == Some("error") {
        return Err(ExtractError::unavailable(format!("Red Bull TV: {}", jstr(&session, &["message"]).unwrap_or_default())));
    }
    let token = jstr(&session, &["token"]).ok_or_else(|| ExtractError::parse("Red Bull TV: no session token"))?;
    let (status, video) = http.get_json_status(&format!("https://api.redbull.tv/v3/products/{id}"), &[("Authorization", &token)]).await?;
    if status >= 400 || video.get("err").is_some() || video.get("error").is_some() {
        let why = jstr(&video, &["error"]).or_else(|| jstr(&video, &["err"])).unwrap_or_else(|| format!("answered {status}"));
        return Err(ExtractError::unavailable(format!("Red Bull TV: {why}")));
    }
    let mut title = jstr(&video, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.to_string());
    if let Some(sub) = jstr(&video, &["subheading"]).filter(|s| !s.is_empty()) {
        title = format!("{title} - {sub}");
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for r in video["resources"].as_array().into_iter().flatten().filter_map(|r| r.as_str()) {
        if let Some(rest) = r.strip_prefix("closed_caption_") {
            let ext = rest.split('_').next().unwrap_or("");
            if !ext.is_empty() {
                subtitles.entry("en".into()).or_default().push(Subtitle { url: format!("https://resources.redbull.tv/{id}/{r}"), ext: ext.into(), name: None });
            }
        }
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "RedBullTV".into(),
        webpage_url: url.to_string(),
        description: jstr(&video, &["long_description"]).or_else(|| jstr(&video, &["short_description"])),
        duration: jnum(&video, &["duration"]).map(|d| d / 1000.0),
        formats: vec![Format::hls("hls", &format!("https://dms.redbull.tv/v3/{id}/{token}/playlist.m3u8"))],
        subtitles,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Product(id) => product(http, url, &id).await,
        Kind::Embed(rrn) => {
            let id = asset_of(http, &rrn).await?;
            product(http, url, &id).await
        }
        Kind::Slug(region, lang, t, slug) => {
            let t = match t.as_str() {
                "episodes" => "episode-videos".to_string(),
                "live" => "live-videos".to_string(),
                other => other.to_string(),
            };
            let q = format!(
                "https://www.redbull.com/v3/api/graphql/v1/v3/query/{}?filter[type]={}&filter[uriSlug]={}&rb3Schema=v1:hero",
                locale_chain(&region, &lang),
                enc(&t),
                enc(&slug)
            );
            let d = rb_json(http, &q, &[]).await?;
            let rrn = jstr(&d, &["data", "id"]).ok_or_else(|| ExtractError::unavailable("Red Bull: no video at this address"))?;
            let id = asset_of(http, &rrn).await?;
            product(http, url, &id).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.redbull.tv/video/AP-1Q6XCDTAN1W11"), Some(Kind::Product("AP-1Q6XCDTAN1W11".into())));
        assert_eq!(
            kind("https://www.redbull.com/int-en/tv/video/AP-1UWHCAR9S1W11/rob-meets-sam-gaze?playlist=playlists::3f81040a-2f31-4832-8e2e-545b1d39d173"),
            Some(Kind::Product("AP-1UWHCAR9S1W11".into()))
        );
        assert_eq!(kind("https://www.redbull.com/us-en/videos/AP-1YM9QCYE52111"), Some(Kind::Product("AP-1YM9QCYE52111".into())));
        assert_eq!(kind("https://www.redbull.com/us-en/events/AP-1XV2K61Q51W11/live/AP-1XUJ86FDH1W11"), Some(Kind::Product("AP-1XUJ86FDH1W11".into())));
        assert_eq!(kind("https://www.redbull.com/int-en/films/AP-1ZSMAW8FH2111"), Some(Kind::Product("AP-1ZSMAW8FH2111".into())));
        assert_eq!(
            kind("https://www.redbull.com/embed/rrn:content:episode-videos:f3021f4f-3ed4-51ac-915a-11987126e405:en-INT"),
            Some(Kind::Embed("rrn:content:episode-videos:f3021f4f-3ed4-51ac-915a-11987126e405:en-INT".into()))
        );
        assert_eq!(
            kind("https://www.redbull.com/int-en/tv/video/rrn:content:live-videos:e3e6feb4-e95f-50b7-962a-c70f8fd13c73/mens-dh-finals-fort-william"),
            Some(Kind::Embed("rrn:content:live-videos:e3e6feb4-e95f-50b7-962a-c70f8fd13c73:en-INT".into()))
        );
        assert_eq!(
            kind("https://www.redbull.com/int-en/episodes/grime-hashtags-s02-e04"),
            Some(Kind::Slug("int".into(), "en".into(), "episodes".into(), "grime-hashtags-s02-e04".into()))
        );
        assert!(matches!(kind("https://www.redbull.com/int-en/recap-videos/uci-mountain-bike-world-cup-2017-mens-xco-finals-from-vallnord"), Some(Kind::Slug(..))));
        assert!(matches!(kind("https://www.redbull.com/gb-en/live/fia-wrc-saturday-recap-estonia"), Some(Kind::Slug(..))));
        assert_eq!(kind("https://www.redbull.com/int-en/energydrink"), None);
        assert_eq!(locale_chain("gb", "en"), "en-GB>en-INT");
        assert_eq!(locale_chain("mx", "es"), "es-MX>es-LAT>es-INT");
        assert_eq!(locale_chain("int", "en"), "en-INT");
    }
}
