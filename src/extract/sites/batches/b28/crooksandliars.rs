//! Crooks and Liars videos: the embed player (`embed.crooksandliars.com/embed/<id>`, `/v/<id>`), whose `manifest`
//! lists the MP4 and WebM files, and the site's posts (`crooksandliars.com/<yyyy>/<mm>/<slug>`), which embed it.

use super::common::{page, re, set_time};
use crate::extract::util::{json_after, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn embed_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://embed\.crooksandliars\.com/(?:embed|v)/([A-Za-z0-9]+)").captures(url).map(|c| c[1].to_string())
}

fn is_post(url: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?crooksandliars\.com/\d{4}/\d{2}/[^/?#]+").is_match(url)
}

pub fn matches(url: &str) -> bool {
    embed_id(url).is_some() || is_post(url)
}

/// The embed a post plays.
fn embed_in(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"<(?:iframe[^>]+src|param[^>]+value)=["'](?:https?:)?//embed\.crooksandliars\.com/(?:embed|v)/([A-Za-z0-9]+)"#)
        .captures(html)
        .map(|c| c[1].to_string())
}

/// Rank of a flavour, worst first (yt-dlp's `qualities`).
fn quality(ty: &str) -> i32 {
    ["webm_low", "mp4_low", "webm_high", "mp4_high"].iter().position(|t| *t == ty).map(|p| p as i32).unwrap_or(-1)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = match embed_id(url) {
        Some(id) => id,
        None if is_post(url) => {
            let (_, html) = page(http, url, "Crooks and Liars").await?;
            embed_in(&html).ok_or_else(|| ExtractError::unavailable("Crooks and Liars: no video in this post"))?
        }
        None => return Err(ExtractError::unsupported(url)),
    };
    let (_, html) = page(http, &format!("https://embed.crooksandliars.com/embed/{id}"), "Crooks and Liars").await?;
    let manifest = json_after(&html, "var manifest =").ok_or_else(|| ExtractError::parse("Crooks and Liars: no player manifest"))?;
    let mut formats: Vec<Format> = manifest["flavors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| jstr(f, &["mime"]).is_some_and(|m| m.starts_with("video/")))
        .filter_map(|f| {
            let ty = jstr(f, &["type"]).unwrap_or_else(|| "http".into());
            let u = jstr(f, &["url"])?;
            let ext = if ty.starts_with("webm") { "webm" } else { "mp4" };
            let mut fmt = Format::http(&ty, &u, ext);
            fmt.preference = Some(quality(&ty));
            Some(fmt)
        })
        .collect();
    formats.sort_by_key(|f| f.preference.unwrap_or(-1));
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Crooks and Liars: no video files"));
    }
    let mut m = Media {
        title: jstr(&manifest, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "CrooksAndLiars".into(),
        webpage_url: url.to_string(),
        description: jstr(&manifest, &["description"]),
        thumbnail: jstr(&manifest, &["poster"]).map(|p| if p.starts_with("//") { format!("https:{p}") } else { p }),
        uploader: jstr(&manifest, &["author"]),
        duration: jnum(&manifest, &["duration"]),
        formats,
        ..Default::default()
    };
    set_time(&mut m, jnum(&manifest, &["created"]).map(|t| t as i64));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(embed_id("https://embed.crooksandliars.com/embed/8RUoRhRi").as_deref(), Some("8RUoRhRi"));
        assert_eq!(embed_id("http://embed.crooksandliars.com/v/MTE3MjUtMzQ2MzA").as_deref(), Some("MTE3MjUtMzQ2MzA"));
        assert!(matches("https://crooksandliars.com/2015/04/fox-friends-says-protecting-atheists"));
        assert!(!matches("https://crooksandliars.com/team/heather"));
        assert_eq!(embed_in(r#"<iframe width="600" src="//embed.crooksandliars.com/embed/8RUoRhRi" >"#).as_deref(), Some("8RUoRhRi"));
        assert!(quality("mp4_high") > quality("webm_low"));
    }
}
