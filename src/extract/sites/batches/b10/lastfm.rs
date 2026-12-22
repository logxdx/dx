//! Last.fm tracks (`last.fm/music/<artist>/_/<track>`), artist/album/tag pages (`last.fm/music/<artist>[/<album>]`,
//! `last.fm/tag/<tag>[/tracks]`) and user playlists (`last.fm/user/<user>/playlists/<id>`), as yt-dlp's LastFMIE,
//! LastFMPlaylistIE and LastFMUserIE read them: Last.fm plays tracks from YouTube, so a track is its YouTube video and a
//! list page is the playlist of the YouTube videos it links (every page of it, or only the `?page=N` asked for). Last.fm
//! sometimes answers a bot check ("Client Challenge"), which dx reports as BLOCKED.

use super::common::{page, youtube_watch};
use crate::extract::util::{html_unescape, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Track,
    /// A list page: its id (the artist, tag or playlist id).
    List(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    let h = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if h != "last.fm" && h != "www.last.fm" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["music", _, _, _, ..] => Some(Kind::Track),
        ["music" | "tag", id] | ["music" | "tag", id, _] => Some(Kind::List(decode(id))),
        ["user", _, "playlists", id, ..] => Some(Kind::List(decode(id))),
        _ => None,
    }
}

fn decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()
}

fn with_page(url: &str, n: u32) -> String {
    let Ok(mut u) = url::Url::parse(url) else { return url.to_string() };
    u.set_fragment(None);
    let pairs: Vec<(String, String)> = u.query_pairs().filter(|(k, _)| k != "page").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    u.query_pairs_mut().clear().extend_pairs(pairs).append_pair("page", &n.to_string());
    u.to_string()
}

fn youtube_links(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-youtube-url="([^"]+)""#).unwrap());
    re.captures_iter(html).filter_map(|c| youtube_watch(&html_unescape(&c[1]))).collect()
}

fn playlink(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)class="header-new-playlink"\s+href="([^"]+)""#).unwrap());
    re.captures(html).map(|c| html_unescape(&c[1]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Track => {
            let (_, html) = page(http, url, "last.fm").await?;
            let link = playlink(&html).ok_or_else(|| ExtractError::unavailable("Last.fm: this track has no video to play"))?;
            Ok(Extracted::Url { url: youtube_watch(&link).unwrap_or(link) })
        }
        Kind::List(id) => {
            let single = query_param(url, "page").and_then(|p| p.parse::<u32>().ok());
            let mut seen = std::collections::HashSet::new();
            let mut entries = Vec::new();
            for n in single.unwrap_or(1)..single.map_or(200, |s| s + 1) {
                let (_, html) = page(http, &with_page(url, n), "last.fm").await?;
                let links = youtube_links(&html);
                if links.is_empty() {
                    break;
                }
                entries.extend(links.into_iter().filter(|l| seen.insert(l.clone())).map(|u| Entry { url: u, ..Default::default() }));
            }
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: id,
                extractor: "lastfm:playlist".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.last.fm/music/Oasis/_/Wonderwall"), Some(Kind::Track));
        assert_eq!(kind("https://www.last.fm/music/Guns+N%27+Roses/_/Sweet+Child+o%27+Mine"), Some(Kind::Track));
        assert_eq!(kind("https://www.last.fm/music/Oasis/(What%27s+the+Story)+Morning+Glory%3F"), Some(Kind::List("Oasis".into())));
        assert_eq!(kind("https://www.last.fm/music/Oasis?top_tracks_date_preset=ALL#top-tracks"), Some(Kind::List("Oasis".into())));
        assert_eq!(kind("https://www.last.fm/music/Oasis/+tracks?page=2"), Some(Kind::List("Oasis".into())));
        assert_eq!(kind("https://www.last.fm/tag/rock/tracks"), Some(Kind::List("rock".into())));
        assert_eq!(kind("https://www.last.fm/user/mehq/playlists/12319471"), Some(Kind::List("12319471".into())));
        assert_eq!(kind("https://www.last.fm/user/mehq"), None);
        assert_eq!(with_page("https://www.last.fm/music/Oasis/+tracks?page=2&x=1#top", 3), "https://www.last.fm/music/Oasis/+tracks?x=1&page=3");
    }

    #[test]
    fn pages() {
        let html = r#"<a data-youtube-url="https://www.youtube.com/watch?v=6hzrDeceEKc" class="x"></a>
            <a class="header-new-playlink"
               href="https://www.youtube.com/watch?v=6hzrDeceEKc">"#;
        assert_eq!(youtube_links(html), vec!["https://www.youtube.com/watch?v=6hzrDeceEKc".to_string()]);
        assert_eq!(playlink(html).as_deref(), Some("https://www.youtube.com/watch?v=6hzrDeceEKc"));
    }
}
