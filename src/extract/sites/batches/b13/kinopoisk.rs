//! KinoPoisk (`kinopoisk.ru/film/<n>`): the free trailer or film the OTT widget (`ott-widget.kinopoisk.ru`) plays, an
//! HLS stream, with the film's title, description and age rating. The widget served Russia only, and its host no
//! longer resolves (December 2026).

use super::common::cap;
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn film_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?kinopoisk\.ru/film/(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    film_id(url).is_some()
}

/// The `models` object of the widget page's `<script type="application/json">`.
fn models(page: &str) -> Option<Value> {
    let raw = cap(r#"(?s)<script[^>]+\btype=["']application/json[^>]+>(.+?)<"#, page, "")?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v.get("models").cloned()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = film_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let widget = format!("https://ott-widget.kinopoisk.ru/v1/kp/?kpId={id}");
    let (_, page) = http.get_text(&widget, &[]).await.map_err(|e| match e.code {
        "NETWORK" => ExtractError::unavailable(format!("KinoPoisk's OTT widget did not answer (it may be retired): {}", e.message)),
        "HTTP_FORBIDDEN" => ExtractError::new("GEO_BLOCKED", format!("KinoPoisk's player answers from Russia only ({})", e.message)),
        _ => e,
    })?;
    let data = models(&page).ok_or_else(|| ExtractError::parse("KinoPoisk: no player data in the widget"))?;
    let film = &data["filmStatus"];
    let m3u8 = jstr(&data, &["playlistEntity", "uri"]).ok_or_else(|| ExtractError::unavailable("KinoPoisk: no free stream for this film"))?;
    let title = jstr(film, &["title"]).or_else(|| jstr(film, &["originalTitle"])).unwrap_or_else(|| id.clone());
    let description = ["descriptscription", "description", "shortDescriptscription", "shortDescription"].iter().find_map(|k| jstr(film, &[k]));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "KinoPoisk".into(),
        webpage_url: format!("https://www.kinopoisk.ru/film/{id}/"),
        description,
        thumbnail: jstr(film, &["coverUrl"]).or_else(|| jstr(film, &["posterUrl"])),
        duration: jnum(film, &["duration"]),
        age_limit: jnum(film, &["restrictionAge"]).map(|a| a as u32),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_widget() {
        assert_eq!(film_id("https://www.kinopoisk.ru/film/81041/watch/").as_deref(), Some("81041"));
        assert_eq!(film_id("https://www.kinopoisk.ru/film/81041").as_deref(), Some("81041"));
        assert!(film_id("https://www.kinopoisk.ru/series/464963/").is_none());
        let page = r#"<html><script type="application/json" id="x">{"models":{"filmStatus":{"title":"A","duration":10},"playlistEntity":{"uri":"https://e/x.m3u8"}}}</script>"#;
        let m = models(page).unwrap();
        assert_eq!(jstr(&m, &["playlistEntity", "uri"]).as_deref(), Some("https://e/x.m3u8"));
    }
}
