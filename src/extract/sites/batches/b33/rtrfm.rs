//! RTRFM, the Perth community radio station (`rtrfm.com.au/shows/<show>/` for the latest episode,
//! `rtrfm.com.au/show-episode/<show>-<date>/`): the episode's MP3 from the station's restream service
//! (`restreams.rtrfm.com.au/rzz?n=<show>&d=<date>`). The show and date come from the page: yt-dlp's
//! `.playShow('show', 'date', 'title')` call, or today's `<section x-data="restream" data-name=.. data-slug=..
//! data-date=..>`.

use super::common::cap;
use crate::extract::util::{html_unescape, jstr, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn display_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?rtrfm\.com\.au/(?:shows|show-episode)/([^/?#&]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// (show slug, date, show title).
fn details(html: &str) -> Option<(String, String, String)> {
    let re = crate::extract::util::regex_cached(r#"\.playShow(?:From)?\(['"]([^'"]+)['"],\s*['"]([0-9]{4}-[0-9]{2}-[0-9]{2})['"],\s*['"]([^'"]+)['"]"#).ok()?;
    if let Some(c) = re.captures(html) {
        return Some((c[1].to_string(), c[2].to_string(), html_unescape(&c[3])));
    }
    let tag = cap(r#"(<section[^>]+x-data=["']restream["'][^>]*>)"#, html, "")?;
    let attr = |n: &str| cap(&format!(r#"\b{n}=["']([^"']*)["']"#), &tag, "").filter(|s| !s.is_empty());
    let date = attr("data-date").filter(|d| crate::extract::util::regex_cached(r"^\d{4}-\d{2}-\d{2}$").map(|r| r.is_match(d)).unwrap_or(false))?;
    Some((attr("data-slug")?, date, html_unescape(&attr("data-name")?)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("RTRFM: no such show or episode") } else { e })?;
    let (show, date, title) = details(&html).ok_or_else(|| ExtractError::unavailable("RTRFM: no episode to play on this page"))?;
    let api = format!("https://restreams.rtrfm.com.au/rzz?n={}&d={date}", crate::extract::util::enc(&show));
    let d = http.get_json(&api, &[]).await?;
    let audio = jstr(&d, &["u"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("RTRFM: no audio for this episode"))?;
    // An .mp4 link is the service's only sign that the episode has expired (it would answer 403 or 404).
    if audio.contains(".mp4") {
        return Err(ExtractError::unavailable("RTRFM: this episode has expired or there was none on that date"));
    }
    Ok(Extracted::Video(Media {
        id: format!("{show}-{date}"),
        title: format!("{title} {date}"),
        extractor: "RTRFM".into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description"]),
        upload_date: Some(date.replace('-', "")),
        formats: vec![Format::http("mp3", &audio, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(display_id("https://rtrfm.com.au/shows/breakfast/").as_deref(), Some("breakfast"));
        assert_eq!(display_id("https://rtrfm.com.au/show-episode/breakfast-2021-11-11/").as_deref(), Some("breakfast-2021-11-11"));
        assert!(!matches("https://rtrfm.com.au/listen/"));
    }

    #[test]
    fn page_details() {
        let old = r#"<a onclick="rtrfm.playShowFrom('breakfast', '2021-11-11', 'Breakfast with Taylah', 0)">"#;
        assert_eq!(details(old), Some(("breakfast".into(), "2021-11-11".into(), "Breakfast with Taylah".into())));
        let new = r#"<section x-data="restream" @restream:skip.window="$store.restream.play" data-name="Breakfast with Pam" data-slug="breakfast" data-full-slug="" data-date="2026-12-23" data-recap="true">"#;
        assert_eq!(details(new), Some(("breakfast".into(), "2026-12-23".into(), "Breakfast with Pam".into())));
    }
}
