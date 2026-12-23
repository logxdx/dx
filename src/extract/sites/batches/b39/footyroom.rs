//! FootyRoom match highlights (yt-dlp's FootyRoom): `footyroom.com/matches/<id>/...` (the site now answers from
//! footyroom.co, which is matched too). The page's `DataStore.media = [...]` lists the clips; each one's HTML
//! `payload` embeds a player (Streamable in yt-dlp's day, mostly YouTube now), handed on as a playlist entry.

use super::common::{attrs, link, meta_any, playlist, rx};
use crate::extract::util::json_after;
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;

fn match_id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?footyroom\.com?/matches/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    match_id(url).is_some()
}

/// The embedded player link of one clip's HTML payload: a Streamable embed first (yt-dlp's
/// `StreamableIE._extract_url`), else the first iframe.
fn embed_of(payload: &str) -> Option<String> {
    let all: Vec<String> = rx(r"(?is)<iframe\b[^>]*>")
        .find_iter(payload)
        .filter_map(|m| attrs(m.as_str()).get("src").cloned())
        .map(|s| if s.starts_with("//") { format!("https:{s}") } else { s })
        .filter(|s| s.starts_with("http"))
        .collect();
    all.iter().find(|s| rx(r"^https?://(?:www\.)?streamable\.com/").is_match(s)).or(all.first()).cloned()
}

fn clip_links(media: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in media.as_array().into_iter().flatten() {
        let Some(u) = v["payload"].as_str().and_then(embed_of) else { continue };
        if !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = match_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    let media = json_after(&html, "DataStore.media =").or_else(|| json_after(&html, "DataStore.media=")).ok_or_else(|| ExtractError::parse("FootyRoom: no media data on the page"))?;
    let entries: Vec<_> = clip_links(&media).iter().map(|u| link(u)).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("FootyRoom: no highlight videos for this match"));
    }
    Ok(playlist("FootyRoom", &id, meta_any(&html, &["og:title"]), &final_url, entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_payloads() {
        assert_eq!(match_id("http://footyroom.com/matches/79922154/hull-city-vs-chelsea/review").as_deref(), Some("79922154"));
        assert!(matches("https://footyroom.co/matches/80031965/athletic-club-vs-real-betis/review"));
        assert!(!matches("https://footyroom.co/matches/recent"));
        let media = json!([
            {"payload": "<div style=\"top: 0;\"><iframe src=\"https://www.youtube.com/embed/th3kTsI3B20?rel=0\" style=\"a; b\"></iframe></div>"},
            {"payload": "<iframe src=\"//www.youtube.com/embed/x\"></iframe><iframe src=\"https://streamable.com/e/abcd\"></iframe>"},
            {"payload": null},
        ]);
        assert_eq!(clip_links(&media), vec!["https://www.youtube.com/embed/th3kTsI3B20?rel=0", "https://streamable.com/e/abcd"]);
    }
}
