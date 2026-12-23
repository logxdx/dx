//! Radio ZET podcasts: an episode (`player.radiozet.pl/Podcasty/<show>/<episode>`), its page's player id read
//! through the player's podcast API.

use super::common::search;
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn display_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://player\.radiozet\.pl/Podcasty/.*?/(.+)").ok()?.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let id = search(&page, &[r#"<div[^>]*?\sid="player"[^>]*?\sdata-id=['"]([^'"]+)['"]"#])
        .ok_or_else(|| ExtractError::unavailable("Radio ZET: no podcast player on this page"))?;
    let d = http.get_json(&format!("https://player.radiozet.pl/api/podcasts/getPodcast/(node)/{id}/(station)/radiozet"), &[]).await?;
    let data = &d["data"][0];
    let stream = jstr(data, &["player", "stream"]).ok_or_else(|| ExtractError::unavailable("Radio ZET: no audio for this episode"))?;
    let ext = crate::extract::util::url_ext(&stream).unwrap_or_else(|| "mp3".into());
    let ts = jnum(data, &["published_date"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id,
        title: jstr(data, &["title"]).map(|t| t.trim().to_string()).unwrap_or(display),
        extractor: "RadioZetPodcast".into(),
        webpage_url: url.into(),
        description: jstr(data, &["program", "desc"]).map(|t| t.trim().to_string()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(data, &["program", "image", "original"]),
        duration: jnum(data, &["player", "duration"]),
        channel: jstr(data, &["program", "title"]).map(|t| t.trim().to_string()),
        uploader: jstr(data, &["presenter", "0", "title"]).map(|t| t.trim().to_string()),
        formats: vec![if stream.contains(".m3u8") { Format::hls("hls", &stream) } else { Format::http(&ext, &stream, &ext).audio_only(&ext) }],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            display_id("https://player.radiozet.pl/Podcasty/Nie-Ma-Za-Co/O-przedmiotach-szkolnych-ktore-przydaja-sie-w-zyciu").as_deref(),
            Some("O-przedmiotach-szkolnych-ktore-przydaja-sie-w-zyciu")
        );
        assert!(!matches("https://player.radiozet.pl/Podcasty"));
        assert!(!matches("https://player.radiozet.pl/Podcasty/Gosc-Radia-ZET"));
    }
}
