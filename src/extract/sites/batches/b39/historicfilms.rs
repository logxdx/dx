//! Historic Films archive tapes (yt-dlp's HistoricFilms): `historicfilms.com/tapes/<id>` and `/play<id>`. The page
//! names the tape (`class="tapeId"` or `tapeId: "..."`), and the web copy is
//! `historicfilms.com/video/<tape>_<id>_web.mov`.

use super::common::{meta_any, rx, search};
use crate::extract::util::parse_duration;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn tape_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?historicfilms\.com/(?:tapes/|play)(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    tape_id(url).is_some()
}

fn tape_name(html: &str) -> Option<String> {
    search(html, &[r#"class="tapeId"[^>]*>([^<]+)<"#, r#"tapeId\s*:\s*"([^"]+)""#]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = tape_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::new("NOT_FOUND", "Historic Films: this tape page is gone (the site no longer serves /tapes/ links)")
        } else {
            e
        }
    })?;
    let tape = tape_name(&html).ok_or_else(|| ExtractError::parse("Historic Films: no tape id on the page"))?;
    Ok(Extracted::Video(Media {
        title: meta_any(&html, &["og:title"]).unwrap_or_else(|| format!("Historic Films tape {id}")),
        description: meta_any(&html, &["og:description"]),
        thumbnail: meta_any(&html, &["thumbnailurl", "og:image"]),
        duration: meta_any(&html, &["duration"]).and_then(|d| parse_duration(&d)),
        formats: vec![Format::http("mov", &format!("http://www.historicfilms.com/video/{tape}_{id}_web.mov"), "mov")],
        id,
        extractor: "HistoricFilms".into(),
        webpage_url: url.into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_tape() {
        assert_eq!(tape_id("http://www.historicfilms.com/tapes/4728").as_deref(), Some("4728"));
        assert_eq!(tape_id("https://historicfilms.com/play4728").as_deref(), Some("4728"));
        assert!(!matches("https://www.historicfilms.com/?reel=11716"));
        assert_eq!(tape_name(r#"<span class="tapeId">F-4214</span>"#).as_deref(), Some("F-4214"));
        assert_eq!(tape_name(r#"var t = {tapeId: "F-4214"};"#).as_deref(), Some("F-4214"));
    }
}
