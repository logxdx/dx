//! Mzaalo (yt-dlp's Mzaalo): `mzaalo.com/play|watch/movie|original|clip/<uuid>/<slug>`. The platform API (with the
//! web app's public API-gateway key) gives the HLS stream, subtitles and metadata of a movie or episode
//! (`api/v2/player/details`) or a clip (`partner/streamurl`).

use super::common::{json, re};
use crate::extract::util::{jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const SITE: &str = "Mzaalo";
// The web app's public API Management key, sent by every browser.
const APIM_KEY: &str = "1d0caac2702049b89a305929fdf4cbae";

/// (type, id).
fn parts(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"(?i)^https?://(?:www\.)?mzaalo\.com/(?:play|watch)/(movie|original|clip)/([a-f0-9-]+)/[\w-]+").captures(url)?;
    Some((c[1].to_ascii_lowercase(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn api_path(kind: &str, id: &str) -> String {
    if kind == "clip" {
        format!("partner/streamurl?&assetId={id}&getClipDetails=YES")
    } else {
        format!("api/v2/player/details?assetType={}&assetId={id}", kind.to_ascii_uppercase())
    }
}

/// yt-dlp's `parse_age_limit`: `13`, `13+`, `U/A 13+`, `PG-13`, `A` (18).
fn age_limit(s: &str) -> Option<u32> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&RE, r"(\d{1,2})\+?\s*$").captures(s.trim()) {
        return c[1].parse().ok();
    }
    match s.trim().to_ascii_uppercase().as_str() {
        "U" | "G" | "TV-Y" | "TV-G" => Some(0),
        "UA" | "U/A" | "PG" | "TV-PG" => Some(10),
        "R" => Some(16),
        "A" | "NC-17" | "TV-MA" => Some(18),
        _ => None,
    }
}

fn media(id: &str, url: &str, d: &Value) -> Option<Media> {
    let stream = jstr(d, &["streamURL"]).filter(|u| u.starts_with("http"))?;
    let lang = jstr(d, &["language"]).map(|l| l.to_lowercase());
    let mut f = Format::hls("hls", &stream);
    f.language = lang;
    let mut subtitles = BTreeMap::new();
    if let Some(subs) = d["subtitles"].as_object() {
        for (l, u) in subs {
            if let Some(u) = u.as_str().filter(|u| u.starts_with("http")) {
                subtitles.insert(l.clone(), vec![Subtitle { url: u.to_string(), ext: "vtt".into(), name: None }]);
            }
        }
    }
    let thumbnails: Vec<Thumbnail> = d["images"]
        .as_array()
        .map(|a| a.iter().filter_map(|i| i.as_str().filter(|u| u.starts_with("http"))).map(|u| Thumbnail { url: u.to_string(), width: None, height: None }).collect())
        .or_else(|| d["images"].as_object().map(|o| o.values().filter_map(|i| i.as_str().filter(|u| u.starts_with("http"))).map(|u| Thumbnail { url: u.to_string(), width: None, height: None }).collect()))
        .unwrap_or_default();
    Some(Media {
        id: id.to_string(),
        title: jstr(d, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Mzaalo".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["description"]),
        duration: jstr(d, &["duration"]).and_then(|s| parse_duration(&s)),
        age_limit: jstr(d, &["maturity_rating"]).and_then(|s| age_limit(&s)),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        tags: d["genre"].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(str::to_string)).collect(),
        formats: vec![f],
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let v = json(http, &format!("https://production.mzaalo.com/platform/{}", api_path(&kind, &id)), SITE, &[("Ocp-Apim-Subscription-Key", APIM_KEY)]).await?;
    let m = media(&id, url, &v["data"]).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no stream for this title")))?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_answer() {
        assert_eq!(
            parts("https://www.mzaalo.com/play/movie/c0958d9f-f90e-4503-a755-44358758921d/Jamun"),
            Some(("movie".into(), "c0958d9f-f90e-4503-a755-44358758921d".into()))
        );
        assert_eq!(parts("https://mzaalo.com/watch/MOVIE/389c892d-0b65-4019-bf73-d4edcb1c014f/Chalo-Dilli").map(|p| p.0), Some("movie".into()));
        assert_eq!(
            parts("https://www.mzaalo.com/play/original/93d42b2b-f373-4c2d-bca4-997412cb069d/Modi-Season-2-CM-TO-PM/Episode-1:Decision,-Not-Promises").map(|p| p.0),
            Some("original".into())
        );
        assert_eq!(api_path("clip", "x"), "partner/streamurl?&assetId=x&getClipDetails=YES");
        assert_eq!(api_path("movie", "x"), "api/v2/player/details?assetType=MOVIE&assetId=x");
        let d = serde_json::json!({"streamURL":"https://s/m.m3u8","title":"Jamun","language":"HIN","duration":"01:32:07","maturity_rating":"U/A 13+",
            "subtitles":{"en":"https://s/en.vtt","hi":""},"images":["https://s/1.jpg"],"genre":["Drama"]});
        let m = media("id", "u", &d).unwrap();
        assert_eq!((m.duration, m.age_limit), (Some(5527.0), Some(13)));
        assert_eq!(m.formats[0].language.as_deref(), Some("hin"));
        assert_eq!(m.subtitles.keys().collect::<Vec<_>>(), ["en"]);
        assert_eq!(m.tags, ["Drama"]);
    }
}
