//! Caracol TV Play (`play.caracoltv.com/videoDetails/<id>`), as yt-dlp's CaracolTvPlay: the site's `coreConfig.js`
//! names the Inmobly app key and secret, which buy a bearer token; the feed API then gives the video (an HLS link) or
//! a series' seasons and episodes.
//!
//! yt-dlp signs in with a guest account whose password it hard-codes; dx does not carry that password, so it asks the
//! feed with the app token alone. The Inmobly gateway (`eu-gateway.inmobly.com`) is gone from DNS and the service has
//! moved to `ditu.caracoltv.com`, so these links now end in EXTRACTOR_FAILED.

use super::common::{b64, rx, search};
use crate::extract::util::{jstr, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

const GATEWAY: &str = "https://eu-gateway.inmobly.com";

fn id(url: &str) -> Option<String> {
    rx(r"^https?://play\.caracoltv\.com/videoDetails/([^/?#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

/// `live: { key: '...', secret: '...' }` of the config script's `mediation` block.
fn app_keys(js: &str) -> Option<(String, String)> {
    let at = js.find("mediation")?;
    let block = &js[at..];
    let live = &block[block.find("live")?..];
    let key = search(live, &[r#"\bkey\s*:\s*['"]([0-9a-f]+)['"]"#])?;
    let secret = search(live, &[r#"\bsecret\s*:\s*['"]([0-9a-f]+)['"]"#])?;
    Some((key, secret))
}

fn failed(why: &str) -> ExtractError {
    ExtractError::new(
        "EXTRACTOR_FAILED",
        format!("Caracol TV Play: {why}; its Inmobly API is gone and the service moved to ditu.caracoltv.com"),
    )
}

fn video(v: &Value, url: &str) -> Option<Media> {
    let m3u8 = jstr(v, &["stream_url"]).filter(|u| u.starts_with("http"))?;
    let id = jstr(v, &["id"]).or_else(|| v.get("id").map(|i| i.to_string()))?;
    let thumbnails = v
        .get("extra_thumbs")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some(Thumbnail {
                url: jstr(t, &["thumb_url"])?,
                width: t.get("width").and_then(|w| w.as_u64()).map(|w| w as u32),
                height: t.get("height").and_then(|h| h.as_u64()).map(|h| h as u32),
            })
        })
        .collect();
    Some(Media {
        title: jstr(v, &["name"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "caracoltv-play".into(),
        webpage_url: url.to_string(),
        description: jstr(v, &["description"]),
        thumbnails,
        is_live: Some(v.get("entry_type").and_then(|t| t.as_i64()) == Some(3)),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let sid = id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, home) = http.get_text("https://play.caracoltv.com/", &[]).await?;
    let cfg_path = search(&home, &[r#"<script[^>]+src\s*=\s*"([^"]+coreConfig.js[^"]+)"#])
        .ok_or_else(|| failed("the site no longer ships coreConfig.js"))?;
    let (_, js) = http.get_text(&url_join("https://play.caracoltv.com/", &cfg_path), &[]).await?;
    let (key, secret) = app_keys(&js).ok_or_else(|| failed("no app key in coreConfig.js"))?;
    let basic = format!("Basic {}", b64(format!("{key}:{secret}").as_bytes()));
    let tok = http
        .post_empty(&format!("{GATEWAY}/applications/oauth"), &[("Authorization", &basic)])
        .await
        .map_err(|e| failed(&e.message))?;
    let bearer = format!("Bearer {}", jstr(&tok, &["token"]).ok_or_else(|| failed("no app token"))?);
    let feed = http.get_json(&format!("{GATEWAY}/feed?include_ids={sid}"), &[("Authorization", &bearer)]).await.map_err(|e| failed(&e.message))?;
    let item = feed.get("items").and_then(|i| i.as_array()).and_then(|i| i.first()).cloned()
        .ok_or_else(|| ExtractError::unavailable("Caracol TV Play: no such video"))?;
    let seasons = item.get("seasons").and_then(|s| s.as_array()).cloned().unwrap_or_default();
    if seasons.is_empty() {
        return video(&item, url).map(Extracted::Video).ok_or_else(|| ExtractError::login("Caracol TV Play: no stream without an account"));
    }
    let mut entries = Vec::new();
    for season in &seasons {
        let Some(season_id) = jstr(season, &["id"]).or_else(|| season.get("id").map(|i| i.to_string())) else { continue };
        let eps = http.get_json(&format!("{GATEWAY}/feed?season_id={season_id}"), &[("Authorization", &bearer)]).await?;
        for ep in eps.get("items").and_then(|i| i.as_array()).into_iter().flatten() {
            if let Some(m) = video(ep, url) {
                entries.push(Entry { url: m.formats[0].url.clone(), id: Some(m.id), title: Some(m.title), ..Default::default() });
            }
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: sid.clone(),
        title: jstr(&item, &["name"]).unwrap_or(sid),
        extractor: "caracoltv-play".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(id("https://play.caracoltv.com/videoDetails/OTo4NGFmNjUwOWQ2ZmM0NTg2YWRiOWU0MGNhOWViOWJkYQ==").as_deref(), Some("OTo4NGFmNjUwOWQ2ZmM0NTg2YWRiOWU0MGNhOWViOWJkYQ=="));
        assert_eq!(id("https://play.caracoltv.com/videoDetails/MzoxX3BwbjRmNjB1").as_deref(), Some("MzoxX3BwbjRmNjB1"));
        assert!(matches("https://play.caracoltv.com/videoDetails/OTo3OWM4ZTliYzQxMmM0MTMxYTk4Mjk2YjdjNGQ4NGRkOQ==/ella?season=0"));
        assert!(!matches("https://play.caracoltv.com/"));
    }

    #[test]
    fn keys() {
        let js = "x={mediation:{vod:{a:1},live:{key:'abc123',secret:'def456'}}}";
        assert_eq!(app_keys(js), Some(("abc123".into(), "def456".into())));
    }
}
