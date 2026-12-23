//! 2M (Morocco): replays (`2m.ma/<lang>/replay/single/<id>`) and news articles (`2m.ma/<lang>/news/<slug>`), through
//! the site's API, which names the video file. The site sits behind a Cloudflare bot check (answered BLOCKED).

use super::common::re;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Replay(String),
    News(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    static REPLAY: OnceLock<regex::Regex> = OnceLock::new();
    static NEWS: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&REPLAY, r"^https?://(?:www\.)?2m\.ma/[^/]+/replay/single/([\w.]{1,24})").captures(url) {
        return Some(Kind::Replay(c[1].to_string()));
    }
    let c = re(&NEWS, r"^https?://(?:www\.)?2m\.ma/(\w+)/news/([^/#?]+)").captures(url)?;
    Some(Kind::News(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn format_of(u: &str) -> Format {
    match crate::extract::util::url_ext(u).as_deref() {
        Some("m3u8") => Format::hls("hls", u),
        e => Format::http("http", u, e.unwrap_or("mp4")),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, title, link, description, extractor) = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Replay(id) => {
            let d = http.get_json(&format!("https://2m.ma/api/watchDetail/{id}"), &[]).await?;
            let v = &d["response"]["News"];
            (id, jstr(v, &["titre"]), jstr(v, &["url"]), jstr(v, &["description"]), "DeuxM")
        }
        Kind::News(lang, slug) => {
            let d = http.get_json(&format!("https://2m.ma/api/articlesByUrl?lang={lang}&url=/news/{slug}"), &[]).await?;
            let v = &d["response"]["article"][0];
            (jstr(v, &["id"]).unwrap_or(slug), jstr(v, &["title"]), jstr(v, &["image", "0"]), jstr(v, &["content"]), "DeuxMNews")
        }
    };
    let link = link.ok_or_else(|| ExtractError::unavailable("2M: no video for this page"))?;
    Ok(Extracted::Video(Media {
        title: title.unwrap_or(id.clone()),
        id,
        extractor: extractor.into(),
        webpage_url: url.into(),
        description: description.map(|d| super::common::clean_html(&d)).filter(|d| !d.is_empty()),
        formats: vec![format_of(&link)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://2m.ma/fr/replay/single/6351d439b15e1a613b3debe8"), Some(Kind::Replay("6351d439b15e1a613b3debe8".into())));
        assert_eq!(
            kind("https://2m.ma/fr/news/Kan-Ya-Mkan-d%C3%A9poussi%C3%A8re-l-histoire-du-phare-du-Cap-Beddouza-20221028"),
            Some(Kind::News("fr".into(), "Kan-Ya-Mkan-d%C3%A9poussi%C3%A8re-l-histoire-du-phare-du-Cap-Beddouza-20221028".into()))
        );
        assert!(!matches("https://2m.ma/fr"));
    }
}
