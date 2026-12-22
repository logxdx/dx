//! The Hollywood Reporter: video pages (`hollywoodreporter.com/video/<slug>/`), whose showcase card names the player
//! (JW Player or YouTube, handed to dx's extractors; current pages use Connatix, which dx does not support), and
//! video categories (`hollywoodreporter.com/vcategory/<slug>-<id>/`, every page of the category as a playlist).

use super::common::attr;
use crate::extract::util::{host, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use std::sync::OnceLock;

enum Kind {
    Video,
    Category(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "hollywoodreporter.com" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["video", _, ..] => Some(Kind::Video),
        ["vcategory", sid, ..] => {
            let (slug, id) = sid.rsplit_once('-')?;
            (!slug.is_empty() && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| Kind::Category(slug.to_string(), id.to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// (player type, video id) of the page's first showcase card.
fn showcase(html: &str) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<[a-z]+\b[^>]*\bclass\s*=\s*["'][^"']*\bvlanding-video-card__link\b[^"']*["'][^>]*>"#).unwrap());
    let tag = re.find(html)?.as_str();
    Some((attr(tag, "data-video-showcase-type")?, attr(tag, "data-video-showcase-trigger")?))
}

/// The video links of one category page (its `video-playlist-river` section).
fn river_links(html: &str) -> Vec<String> {
    let Some(start) = html.find("video-playlist-river") else { return Vec::new() };
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<a[^>]+href="([^"]+)"[^>]+class="c-title__link"#).unwrap());
    let mut out: Vec<String> = Vec::new();
    for c in re.captures_iter(&html[start..]) {
        if !out.contains(&c[1].to_string()) {
            out.push(c[1].to_string());
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video => {
            let (_, html) = http.get_text(url, &[]).await?;
            let (t, id) = showcase(&html).ok_or_else(|| ExtractError::unavailable("The Hollywood Reporter: no video on this page"))?;
            match t.as_str() {
                "jwplayer" => Ok(Extracted::Url { url: format!("https://cdn.jwplayer.com/v2/media/{id}") }),
                "youtube" => Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={id}") }),
                other => Err(ExtractError::new("UNSUPPORTED_URL", format!("The Hollywood Reporter: this video plays in a {other} player, which dx does not support"))),
            }
        }
        Kind::Category(slug, id) => {
            let mut entries: Vec<Entry> = Vec::new();
            for page in 1..=60 {
                let u = format!("https://www.hollywoodreporter.com/vcategory/{slug}-{id}/page/{page}/");
                let html = match http.get_text(&u, &[]).await {
                    Ok((_, h)) => h,
                    Err(e) if page > 1 && e.code == "NOT_FOUND" => break,
                    Err(e) => return Err(e),
                };
                let links = river_links(&html);
                let before = entries.len();
                for l in links {
                    if !entries.iter().any(|e| e.url == l) {
                        entries.push(Entry { url: l, ..Default::default() });
                    }
                }
                if entries.len() == before {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist { id, title: slug, extractor: "HollywoodReporterPlaylist".into(), webpage_url: url.to_string(), uploader: None, entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert!(matches("https://www.hollywoodreporter.com/video/chris-pine-michelle-rodriguez-dungeons-dragons-cast-directors-on-what-it-took-to-make-film-sxsw-2023/"));
        assert!(matches!(kind("https://www.hollywoodreporter.com/vcategory/heat-vision-breakdown-57822/"), Some(Kind::Category(s, i)) if s == "heat-vision-breakdown" && i == "57822"));
        assert!(!matches("https://www.hollywoodreporter.com/movies/x/"));
        let html = r#"<button class="vlanding-video-card__link lrv-a-unstyle-button"
            data-video-showcase-trigger="zH4jZaR5"
            data-video-showcase-type="jwplayer">"#;
        assert_eq!(showcase(html), Some(("jwplayer".into(), "zH4jZaR5".into())));
        let river = r#"<div class="video-playlist-river"><a href="https://www.hollywoodreporter.com/video/a/" class="c-title__link x">A</a></div>"#;
        assert_eq!(river_links(river), vec!["https://www.hollywoodreporter.com/video/a/"]);
        assert!(crate::extract::sites::jwplayer::matches("https://cdn.jwplayer.com/v2/media/zH4jZaR5"));
    }
}
