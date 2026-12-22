//! Helpers shared by this batch's sites: JW Player media read through dx's JW extractor, regex lookups, picking one
//! item of a page that holds several (`#dx-item=<id>` in the link).

use crate::extract::sites::jwplayer;
use crate::extract::util::html_unescape;
use crate::extract::{ExtractError, Http, Media, Result};
use regex::Regex;

/// JW Player media `id` as a video (from JW's public feed), attributed to `extractor` and `page`.
pub async fn jw_media(http: &Http, id: &str, extractor: &str, page: &str) -> Result<Media> {
    let feed = http.get_json(&format!("https://cdn.jwplayer.com/v2/media/{id}"), &[]).await?;
    let item = feed["playlist"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("JW Player: media not found"))?;
    jwplayer::media_from_item(item, extractor, page)
}

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| {
        Regex::new(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string())
    })
}

/// Like [`search`], HTML entities decoded and trimmed.
pub fn search_html(text: &str, pats: &[&str]) -> Option<String> {
    search(text, pats).map(|s| html_unescape(s.trim())).filter(|s| !s.is_empty())
}

const ITEM: &str = "#dx-item=";

/// `page` with the id of one of its items, for a playlist entry that a second call extracts alone.
pub fn item_link(page: &str, id: &str) -> String {
    format!("{}{ITEM}{}", page.split('#').next().unwrap_or(page), crate::extract::util::enc(id))
}

/// The page without an item id, and the item id when there is one.
pub fn split_item(url: &str) -> (String, Option<String>) {
    match url.split_once(ITEM) {
        Some((base, id)) => {
            let id = url::form_urlencoded::parse(format!("i={id}").as_bytes()).next().map(|(_, v)| v.into_owned());
            (base.to_string(), id.filter(|i| !i.is_empty()))
        }
        None => (url.split('#').next().unwrap_or(url).to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_links_round_trip() {
        let l = item_link("https://www.npr.org/2015/10/21/1/x#frag", "449974205:450325274");
        assert_eq!(split_item(&l), ("https://www.npr.org/2015/10/21/1/x".into(), Some("449974205:450325274".into())));
        assert_eq!(split_item("https://a/b#c"), ("https://a/b".into(), None));
        assert_eq!(search("x data-media-id=\"abcdEFGH\"", &[r"nope(\d)", r#"data-media-id="(\w{8})"#]).as_deref(), Some("abcdEFGH"));
    }
}
