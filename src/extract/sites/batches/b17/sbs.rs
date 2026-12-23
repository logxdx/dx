//! SBS On Demand and SBS News videos (`sbs.com.au/ondemand/video|watch|movie|tv-program|tv-series|news-series/…/<id>`,
//! `?play=<id>`, `sbs.com.au/news/[embeds/]video/<id>`): the `api/v3/video_smil` answer (ThePlatform SMIL, read with
//! batch 04's helper) gives the streams and `video_stream` plus the catalogue the metadata. Australia only: a geo
//! block answers GEO_BLOCKED.

use crate::extract::sites::batches::b04::theplatform::{exception_error, parse_smil, smil_formats};
use crate::extract::util::{date_from_unix, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

const API: &str = "https://www.sbs.com.au/api/v3";

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(
        r"^https?://(?:www\.)?sbs\.com\.au/(?:ondemand(?:/video/(?:single/)?|/(?:movie|tv-program)/[^/]+/|/(?:tv|news)-series/(?:[^/]+/){3}|.*?\bplay=|/watch/)|news/(?:embeds/)?video/)([0-9]+)",
    )
    .ok()?;
    re.captures(url).map(|c| c[1].to_string())
}

/// Australian TV classification to an age limit.
fn age(rating: &str) -> Option<u32> {
    Some(match rating.to_ascii_uppercase().as_str() {
        "P" | "G" | "PG" => 0,
        "C" => 7,
        "M" => 14,
        "MA15+" | "MAV15+" => 15,
        "R18+" => 18,
        _ => return None,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let smil_url = format!("{API}/video_smil?id={id}");
    let r = http
        .client()
        .get(&smil_url)
        .header("User-Agent", &http.user_agent)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("SBS: {e}")))?;
    let xml = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    if xml.contains("Page No Longer Available") {
        return Err(ExtractError::unavailable("SBS: this video is no longer available"));
    }
    let smil = parse_smil(&xml)?;
    let formats = smil_formats(&smil);
    if formats.is_empty() {
        // The CDN says why: a geo block carries `x-error-reason: geo-blocked`.
        if let Ok(h) = http.client().head("https://sbs-vod-prod-01.akamaized.net/").header("User-Agent", &http.user_agent).send().await {
            if h.headers().get_all("x-error-reason").iter().any(|v| v.to_str().unwrap_or("").contains("geo-blocked")) {
                return Err(ExtractError::new("GEO_BLOCKED", "SBS: this video plays only in Australia"));
            }
        }
        if let Some((e, t)) = &smil.exception {
            return Err(exception_error("SBS", e, t));
        }
        return Err(ExtractError::unavailable("SBS: no formats are available"));
    }
    let mut media: Value = http
        .get_json(&format!("{API}/video_stream?id={id}&context=tv"), &[])
        .await
        .ok()
        .map(|v| v["video_object"].clone())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Default::default()));
    if let Ok(Value::Object(cat)) = http.get_json(&format!("https://catalogue.pr.sbsod.com/mpx-media/{id}"), &[]).await {
        if let Some(m) = media.as_object_mut() {
            m.extend(cat);
        }
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for (lang, src) in &smil.subtitles {
        // Forced subtitles get their own language so they don't win over full ones.
        let lang = if src.to_lowercase().ends_with("_fe.vtt") { format!("{lang}-forced") } else { lang.clone() };
        let ext = crate::extract::util::url_ext(src).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: src.clone(), ext, name: None });
    }
    let s = |v: &Value| v.as_str().map(str::to_string);
    let ts = s(&media["datePublished"]).or_else(|| s(&media["publication"]["startDate"])).and_then(|t| unix_from_iso(&t));
    let duration = media["duration"].as_f64().or_else(|| media["duration"].as_str().and_then(parse_duration));
    let rating = s(&media["classificationID"]).or_else(|| s(&media["contentRating"]));
    let thumbnails: Vec<Thumbnail> = media["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let u = t["contentUrl"].as_str().filter(|u| u.starts_with("http"))?;
            Some(Thumbnail { url: u.into(), width: t["width"].as_u64().map(|x| x as u32), height: t["height"].as_u64().map(|x| x as u32) })
        })
        .collect();
    let mut tags: Vec<String> = Vec::new();
    for v in media["consumerAdviceTexts"].as_array().into_iter().chain(media["sbsSubCertification"]["consumerAdvice"].as_array()).flatten() {
        if let Some(t) = v.as_str() {
            tags.push(t.to_string());
        }
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: s(&media["name"]).unwrap_or_else(|| id.clone()),
        extractor: "SBS".into(),
        webpage_url: url.to_string(),
        description: s(&media["description"]),
        channel: s(&media["taxonomy"]["channel"]["name"]),
        uploader: Some("SBSC".into()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration,
        is_live: media["liveStream"].as_bool(),
        age_limit: rating.as_deref().and_then(age),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        tags,
        subtitles,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        for (u, id) in [
            ("http://www.sbs.com.au/ondemand/video/single/320403011771/?source=drupal&vertical=thefeed", "320403011771"),
            ("http://www.sbs.com.au/ondemand/video/320403011771/Dingo-Conservation-The-Feed", "320403011771"),
            ("http://www.sbs.com.au/news/video/471395907773/The-Feed-July-9", "471395907773"),
            ("https://www.sbs.com.au/ondemand/?play=1836638787723", "1836638787723"),
            ("https://www.sbs.com.au/ondemand/program/inside-windsor-castle?play=1283505731842", "1283505731842"),
            ("https://www.sbs.com.au/news/embeds/video/1840778819866", "1840778819866"),
            ("https://www.sbs.com.au/ondemand/watch/1698704451971", "1698704451971"),
            ("https://www.sbs.com.au/ondemand/movie/coherence/1469404227931", "1469404227931"),
            ("https://www.sbs.com.au/ondemand/news-series/dateline/dateline-2022/dateline-s2022-ep26/2072245827515", "2072245827515"),
            ("https://www.sbs.com.au/ondemand/tv-program/autun-romes-forgotten-sister/2116212803602", "2116212803602"),
        ] {
            assert_eq!(video_id(u).as_deref(), Some(id), "{u}");
        }
        assert!(video_id("https://www.sbs.com.au/news/video/national-cabinet/wovxyvf2h").is_none());
        assert_eq!(age("MA15+"), Some(15));
    }
}
