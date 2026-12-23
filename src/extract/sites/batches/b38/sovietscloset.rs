//! SovietsCloset, SovietWomble's stream archive (yt-dlp's SovietsCloset, SovietsClosetPlaylist):
//! - a stream (`sovietscloset.com/video/<id>`): the Nuxt static payload (`/_nuxt/static/<build>/video/<id>/payload.js`)
//!   names the game, category, episode number, date and the Bunny Stream video, played by dx's Bunny support;
//! - a game or one of its categories (`sovietscloset.com/<game>[/<category>]`): its streams, from the site-wide payload.

use super::common::{page, re};
use super::js::nuxt_payload;
use crate::extract::sites::bunnycdn;
use crate::extract::util::{date_from_unix, jstr, smuggle_referer, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "SovietsCloset";

enum Page {
    Video(String),
    List(String),
}

fn page_kind(url: &str) -> Option<Page> {
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    static LIST: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&VIDEO, r"^https?://(?:www\.)?sovietscloset\.com/video/([0-9]+)/?").captures(url) {
        return Some(Page::Video(c[1].to_string()));
    }
    let c = re(&LIST, r"^https?://(?:www\.)?sovietscloset\.com/([^#?]+)").captures(url)?;
    let id = c[1].trim_end_matches('/').to_string();
    (!id.is_empty() && !id.starts_with("video")).then_some(Page::List(id))
}

pub fn matches(url: &str) -> bool {
    page_kind(url).is_some()
}

/// `https://sovietscloset.com/_nuxt/static/<build>` from a page.
fn static_base(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(format!("https://sovietscloset.com{}", &re(&RE, r"(/_nuxt/static/\d+)").captures(html)?[1]))
}

/// The data of a `__NUXT_JSONP__` payload (`data[0]`).
async fn payload(http: &Http, url: &str) -> Result<Value> {
    let (_, js) = page(http, url, SITE).await?;
    let v = nuxt_payload(&js, "__NUXT_JSONP__").ok_or_else(|| ExtractError::parse(format!("{SITE}: unreadable Nuxt payload")))?;
    Ok(v["data"][0].clone())
}

/// yt-dlp's title: `<game>[ - <category>][ #<episode>]` (no category when it is "Misc").
fn title(game: &str, category: Option<&str>, episode: Option<u64>) -> String {
    let mut t = game.to_string();
    if let Some(c) = category.filter(|c| *c != "Misc") {
        t.push_str(&format!(" - {c}"));
    }
    if let Some(n) = episode {
        t.push_str(&format!(" #{n}"));
    }
    t
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = page(http, url, SITE).await?;
    let base = static_base(&html).ok_or_else(|| ExtractError::parse(format!("{SITE}: no static asset base on the page")))?;
    let data = payload(http, &format!("{base}/video/{id}/payload.js")).await?;
    let stream = &data["stream"];
    let bunny = jstr(stream, &["bunnyId"]).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: this stream has no video")))?;
    let game = jstr(stream, &["game", "name"]).unwrap_or_else(|| SITE.to_string());
    let category = jstr(stream, &["subcategory", "name"]);
    let number = stream["number"].as_u64();
    let embed = smuggle_referer(&format!("https://iframe.mediadelivery.net/embed/5105/{bunny}"), "https://sovietscloset.com/");
    let mut m = match bunnycdn::extract(http, &embed).await? {
        Extracted::Video(m) => m,
        _ => return Err(ExtractError::parse(format!("{SITE}: unexpected Bunny answer"))),
    };
    let ts = jstr(stream, &["date"]).and_then(|d| unix_from_iso(&d));
    m.title = title(&game, category.as_deref(), number);
    m.uploader = Some("SovietWomble".into());
    m.uploader_id = Some("SovietWomble".into());
    m.timestamp = ts.or(m.timestamp);
    m.upload_date = ts.map(date_from_unix).or(m.upload_date);
    m.webpage_url = url.to_string();
    m.extractor = "SovietsCloset".into();
    m.http_headers.insert("Referer".into(), "https://iframe.mediadelivery.net/".into());
    Ok(Extracted::Video(m))
}

fn playlist_entries(games: &Value, list_id: &str) -> Option<(String, Vec<Entry>)> {
    let lower = list_id.to_ascii_lowercase();
    let (game_slug, cat_slug) = match lower.split_once('/') {
        Some((g, c)) => (g.to_string(), c.to_string()),
        None => (lower.clone(), "misc".to_string()),
    };
    let game = games.as_array()?.iter().find(|g| jstr(g, &["slug"]).is_some_and(|s| s.to_ascii_lowercase() == game_slug))?;
    let subs = game["subcategories"].as_array()?;
    let cat = subs.iter().find(|c| jstr(c, &["slug"]).is_some_and(|s| s.to_ascii_lowercase() == cat_slug)).or(subs.first())?;
    let cat_slug = jstr(cat, &["slug"]).map(|s| s.to_ascii_lowercase()).unwrap_or(cat_slug);
    let game_name = jstr(game, &["name"]).unwrap_or(game_slug);
    let mut ptitle = game_name.clone();
    if cat_slug != "misc" {
        ptitle.push_str(&format!(" - {}", jstr(cat, &["name"]).unwrap_or(cat_slug)));
    }
    let cat_name = jstr(cat, &["name"]);
    let entries = cat["streams"]
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let sid = jstr(s, &["id"])?;
            Some(Entry {
                url: format!("https://sovietscloset.com/video/{sid}"),
                id: Some(sid),
                title: Some(title(&game_name, cat_name.as_deref(), Some(i as u64 + 1))),
                duration: None,
                uploader: Some("SovietWomble".into()),
            })
        })
        .collect();
    Some((ptitle, entries))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page_kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Video(id) => video(http, url, &id).await,
        Page::List(list_id) => {
            let (_, html) = page(http, url, SITE).await?;
            let base = static_base(&html).ok_or_else(|| ExtractError::parse(format!("{SITE}: no static asset base on the page")))?;
            let data = payload(http, &format!("{base}/payload.js")).await?;
            let (title, entries) = playlist_entries(&data["games"], &list_id).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: no such game or category")))?;
            Ok(Extracted::Playlist(Playlist { id: list_id, title, extractor: "SovietsClosetPlaylist".into(), webpage_url: url.to_string(), uploader: Some("SovietWomble".into()), entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_payload() {
        assert!(matches!(page_kind("https://sovietscloset.com/video/1337"), Some(Page::Video(v)) if v == "1337"));
        assert!(matches!(page_kind("https://sovietscloset.com/arma-3/zeus-games/"), Some(Page::List(l)) if l == "arma-3/zeus-games"));
        assert!(matches!(page_kind("https://sovietscloset.com/The-Witcher"), Some(Page::List(l)) if l == "The-Witcher"));
        assert!(page_kind("https://sovietscloset.com/").is_none());
        assert_eq!(title("The Witcher", Some("Misc"), Some(13)), "The Witcher #13");
        assert_eq!(title("Arma 3", Some("Zeus Games"), Some(5)), "Arma 3 - Zeus Games #5");
        let games = serde_json::json!([{"name":"Arma 3","slug":"Arma-3","subcategories":[{"name":"Misc","slug":"Misc","streams":[{"id":1}]},
            {"name":"Zeus Games","slug":"Zeus-Games","streams":[{"id":1101,"date":"2016-04-12 20:00"},{"id":1105}]}]}]);
        let (t, e) = playlist_entries(&games, "arma-3/zeus-games").unwrap();
        assert_eq!(t, "Arma 3 - Zeus Games");
        assert_eq!(e.iter().map(|e| e.url.as_str()).collect::<Vec<_>>(), ["https://sovietscloset.com/video/1101", "https://sovietscloset.com/video/1105"]);
        assert_eq!(e[1].title.as_deref(), Some("Arma 3 - Zeus Games #2"));
        let (t, e) = playlist_entries(&games, "Arma-3").unwrap();
        assert_eq!((t.as_str(), e.len()), ("Arma 3", 1));
        assert_eq!(unix_from_iso("2017-04-13 13:53"), Some(1492091580));
    }
}
