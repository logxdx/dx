//! INA, the French national audiovisual archive: a video or audio page (`ina.fr/video/<id>/...`,
//! `ina.fr/audio/<id>`, `ina.fr/ina-eclaire-actu/...`, `m.ina.fr/...`). The page names a signed asset link of INA's
//! partner API, which gives the media file.

use super::common::search;
use crate::extract::util::{date_from_iso, html_unescape, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn display_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://(?:(?:www|m)\.)?ina\.fr/(?:[^?#]+/)([\w-]+)").ok()?.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, page) = http.get_text(url, &[]).await?;
    let api = search(&page, &[r#"asset-details-url\s*=\s*["']([^"']+)"#])
        .map(|u| html_unescape(&u))
        .ok_or_else(|| ExtractError::unavailable(format!("INA: no media on this page ({display})")))?;
    let asset = search(&api, &[r"assets/([^?/]+)"]).ok_or_else(|| ExtractError::parse("INA: no asset id"))?;
    let r = http.get_json(&api.replacen(&asset, &format!("{asset}.json"), 1), &[]).await?;
    let file = jstr(&r, &["resourceUrl"]).ok_or_else(|| ExtractError::unavailable("INA: this media is not online"))?;
    let kind = jstr(&r, &["type"]).unwrap_or_default();
    let f = if kind == "audio" { Format::http("http", &file, "mp3").audio_only("mp3") } else { Format::http("http", &file, "mp4") };
    Ok(Extracted::Video(Media {
        id: asset.clone(),
        title: jstr(&r, &["title"]).unwrap_or(asset),
        extractor: "Ina".into(),
        webpage_url: if final_url.is_empty() { url.into() } else { final_url },
        description: jstr(&r, &["description"]),
        upload_date: jstr(&r, &["dateOfBroadcast"]).and_then(|d| date_from_iso(&d)),
        duration: jnum(&r, &["duration"]).filter(|d| *d > 0.0),
        thumbnail: jstr(&r, &["resourceThumbnail"]),
        channel: jstr(&r, &["collectionTitle"]),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(display_id("https://www.ina.fr/video/I12055569/francois-hollande-video.html").as_deref(), Some("francois-hollande-video"));
        assert_eq!(display_id("https://www.ina.fr/audio/P16173408").as_deref(), Some("P16173408"));
        assert_eq!(display_id("http://m.ina.fr/video/I12055569").as_deref(), Some("I12055569"));
        assert_eq!(display_id("https://www.ina.fr/ina-eclaire-actu/arletty-carriere").as_deref(), Some("arletty-carriere"));
        assert!(!matches("https://www.ina.fr/"));
        assert!(!matches("https://www.ina.fr/recherche"));
    }
}
