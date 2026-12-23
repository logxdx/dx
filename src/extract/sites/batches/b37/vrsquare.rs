//! VR SQUARE (`livr.jp`): a video (`/contents/<id>`), a channel (`/channel/<id>`), a category or headline section
//! (`/category/<id>`, `/headline/<id>`) and a search (`/web-search?w=<words>`). A video's status and play-URL web API
//! give its HLS playlist; videos for members answer LOGIN_REQUIRED (pass `--cookies` from a signed-in browser) and
//! app-only ones say so. Lists come from the site's paged AJAX feeds (channel, search) or the section page itself.

use super::common::{attr, clean_html, elements_by_class, re, text_by_class};
use crate::extract::util::{enc, jstr, meta, parse_duration, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const BASE: &str = "https://livr.jp";
const MAX_PAGES: usize = 200;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Channel(String),
    Section(String),
    Search(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    static SEARCH: OnceLock<regex::Regex> = OnceLock::new();
    if re(&SEARCH, r"^https?://livr\.jp/web-search/?\?(?:[^#]+&)?w=[^#]+").is_match(url) {
        return query_param(url, "w").filter(|w| !w.is_empty()).map(Kind::Search);
    }
    let c = re(&RE, r"^https?://livr\.jp/(contents|channel|category|headline)/([\w-]+)").captures(url)?;
    let id = c[2].to_string();
    match &c[1] {
        "contents" => Some(Kind::Video(id)),
        // Channel and section ids are `\w+` in yt-dlp's patterns.
        _ if id.contains('-') => None,
        "channel" => Some(Kind::Channel(id)),
        _ => Some(Kind::Section(id)),
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The video links of a list fragment (its `class="video"` items' `data-url`).
fn video_entries(html: &str) -> Vec<Entry> {
    elements_by_class(html, "video")
        .into_iter()
        .filter_map(|(tag, el)| {
            let path = attr(&tag, "data-url").filter(|p| !p.is_empty())?;
            let path = path.strip_prefix("/contents/").unwrap_or(&path).to_string();
            Some(Entry {
                url: format!("{BASE}/contents/{path}"),
                id: Some(path),
                title: text_by_class(&el, "video-title"),
                ..Default::default()
            })
        })
        .collect()
}

/// Every page of a paged AJAX list (`?p=1, 2, ...`, while it says it has a next page).
async fn paged(http: &Http, path: &str, query: &str) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for page in 1..=MAX_PAGES {
        let d = http.get_json(&format!("{BASE}{path}?p={page}{query}"), &[("X-Requested-With", "XMLHttpRequest")]).await?;
        for frag in d["contents_render_list"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            entries.extend(video_entries(frag));
        }
        let next = d["has_next"].as_bool().or_else(|| d["hasNext"].as_bool()).unwrap_or(false);
        if !next {
            break;
        }
    }
    Ok(entries)
}

fn page_media(id: String, html: &str, playlist: Option<String>, url: &str) -> Media {
    let tags = elements_by_class(html, "search-tag").into_iter().map(|(_, el)| clean_html(&el)).filter(|t| !t.is_empty()).collect();
    Media {
        title: meta(html, &["og:title", "twitter:title"]).unwrap_or_else(|| id.clone()),
        extractor: "vrsquare".into(),
        webpage_url: url.to_string(),
        description: meta(html, &["description"]),
        thumbnail: meta(html, &["og:image"]),
        duration: text_by_class(html, "layout-product-data-time").and_then(|d| parse_duration(&d)),
        tags,
        formats: playlist.into_iter().map(|p| Format::hls("hls", &p)).collect(),
        id,
        ..Default::default()
    }
}

async fn video(http: &Http, id: String, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    if let Ok((_, status)) = http.get_json_status(&format!("{BASE}/webApi/contentsStatus/{id}"), &[]).await {
        if status["result_code"] == "40407" {
            return Err(ExtractError::login("VR SQUARE: this video is for members; pass --cookies from a signed-in browser"));
        }
    }
    let (code, api) = http.get_json_status(&format!("{BASE}/webApi/play/url/{id}"), &[]).await.map_err(|e| {
        if e.message.contains("answered 500") {
            ExtractError::unavailable("VR SQUARE: app-only videos are not supported")
        } else {
            e
        }
    })?;
    if code == 500 {
        return Err(ExtractError::unavailable("VR SQUARE: app-only videos are not supported"));
    }
    let playlist = api["urls"].as_array().into_iter().flatten().find_map(|u| jstr(u, &["url"]));
    if playlist.is_none() {
        if api["result_cd"].as_u64() == Some(40407) {
            return Err(ExtractError::login("VR SQUARE: this video is for members; pass --cookies from a signed-in browser"));
        }
        return Err(ExtractError::unavailable("VR SQUARE: this video can't be played (removed, or not on sale)"));
    }
    Ok(Extracted::Video(page_media(id, &html, playlist, url)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let list = |id: String, title: Option<String>, entries: Vec<Entry>| {
        Extracted::Playlist(Playlist { title: title.unwrap_or_else(|| id.clone()), id, extractor: "vrsquare".into(), webpage_url: url.to_string(), uploader: None, entries })
    };
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => video(http, id, url).await,
        Kind::Channel(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            let entries = paged(http, &format!("/ajax/channel/{id}"), "").await?;
            Ok(list(id, meta(&html, &["og:title"]), entries))
        }
        Kind::Search(words) => {
            let entries = paged(http, "/ajax/web-search", &format!("&w={}", enc(&words))).await?;
            Ok(list(words, None, entries))
        }
        Kind::Section(id) => {
            let (_, html) = http.get_text(url, &[]).await?;
            Ok(list(id, meta(&html, &["og:title"]), video_entries(&html)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://livr.jp/contents/P470896661"), Some(Kind::Video("P470896661".into())));
        assert_eq!(kind("https://livr.jp/channel/H372648599"), Some(Kind::Channel("H372648599".into())));
        assert_eq!(kind("https://livr.jp/category/C133936275"), Some(Kind::Section("C133936275".into())));
        assert_eq!(kind("https://livr.jp/headline/A296449604"), Some(Kind::Section("A296449604".into())));
        assert_eq!(kind("https://livr.jp/web-search?w=%23%E5%B0%8F%E6%A0%97%E6%9C%89%E4%BB%A5"), Some(Kind::Search("#小栗有以".into())));
        assert!(!matches("https://livr.jp/"));
    }

    #[test]
    fn parse() {
        let frag = r#"<li class="video" data-url="/contents/P647641484" data-contentskey="P647641484"><p class="video-image"></p>
            <div class="video-data"><p class="video-title">Title &amp; more</p></div></li>
            <li class="video" data-url="P764143143"></li><a class="search-tag" data-url="/web-search">x</a>"#;
        let e = video_entries(frag);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].url, "https://livr.jp/contents/P647641484");
        assert_eq!(e[0].title.as_deref(), Some("Title & more"));
        assert_eq!(e[1].url, "https://livr.jp/contents/P764143143");
        let html = r#"<meta property="og:title" content="T"><p class="layout-product-data-time">25:15</p>
            <a class="search-tag" href="">AKB48</a><a class="search-tag" href="">VR</a>"#;
        let m = page_media("P1".into(), html, Some("https://x/a.m3u8".into()), "u");
        assert_eq!((m.title.as_str(), m.duration), ("T", Some(1515.0)));
        assert_eq!(m.tags, vec!["AKB48", "VR"]);
    }
}
