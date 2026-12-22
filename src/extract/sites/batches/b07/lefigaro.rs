//! Le Figaro video (`video.lefigaro.fr`): a video page (`/figarotv/<show>/<slug>`, the older `/figaro/video/<slug>/`)
//! or its embed (`/embed/...`) plays a JW Player media named in the page's `<flive-player source-token>` (base64 JSON)
//! or, on older pages, its Next.js `playerData`; it goes to dx's JW extractor under the page's title. A section
//! (`/figaro/<slug>/`) lists its videos through the site's GraphQL API, 20 to a page.

use super::common::{jw_media, next_data, page};
use crate::extract::util::{base64_decode, enc, html_unescape, jnum, jstr, json_ld, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const PAGE_SIZE: u64 = 20;
const LIST_QUERY: &str = "flive-website_UpdateListPage_1fb260f996bca2d78960805ac382544186b3225f5bedb43ad08b9b8abef79af6";

#[derive(Debug, PartialEq)]
enum Page {
    /// A video page (an embed link is mapped to its page).
    Video(String),
    /// A section, by slug.
    Section(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Page> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()? != "video.lefigaro.fr" {
        return None;
    }
    let p = path_parts(url);
    // A video's own page ends in its date (`/figaro/<slug>-20230124`); a section's slug does not.
    let dated = |s: &str| s.len() > 9 && s.as_bytes()[s.len() - 9] == b'-' && s[s.len() - 8..].bytes().all(|b| b.is_ascii_digit());
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["figaro", slug] if dated(slug) => Some(Page::Video(url.split(['?', '#']).next().unwrap_or(url).to_string())),
        ["figaro", slug] => Some(Page::Section(slug.to_string())),
        ["figarotv", .., "dossier", slug] => Some(Page::Section(slug.to_string())),
        ["embed", rest @ ..] if rest.len() >= 2 => Some(Page::Video(format!("https://video.lefigaro.fr/{}", rest.join("/")))),
        ["figaro", "video", _] => Some(Page::Video(url.split(['?', '#']).next().unwrap_or(url).to_string())),
        ["figarotv", _, _, ..] => Some(Page::Video(url.split(['?', '#']).next().unwrap_or(url).to_string())),
        _ => None,
    }
}

/// The JW media id the page plays: `<flive-player source-token="<base64 JSON>">` or Next.js `playerData.videoId`.
fn jw_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<flive-player\b[^>]*\bsource-token=["']([A-Za-z0-9+/=_-]+)["']"#).unwrap());
    for c in re.captures_iter(html) {
        let Some(raw) = base64_decode(&c[1]) else { continue };
        let Ok(v) = serde_json::from_slice::<Value>(&raw) else { continue };
        if jstr(&v, &["provider"]).is_none_or(|p| p == "jwplayer") {
            if let Some(id) = jstr(&v, &["videoId"]) {
                return Some(id);
            }
        }
    }
    let nd = next_data(html)?;
    jstr(&nd, &["props", "pageProps", "initialProps", "pageData", "playerData", "videoId"])
}

async fn list_page(http: &Http, slug: &str, page: u64) -> Result<Value> {
    let vars = json!({"slug": slug, "videosLimit": PAGE_SIZE, "sort": "DESC", "order": "PUBLISHED_AT", "page": page}).to_string();
    let url = format!("https://api-graphql.lefigaro.fr/graphql?id={LIST_QUERY}&variables={}", enc(&vars));
    let v = http.get_json(&url, &[]).await?;
    if v["data"]["playlist"].is_null() {
        return Err(ExtractError::unavailable("Le Figaro: no such video section"));
    }
    Ok(v["data"]["playlist"].clone())
}

fn list_entries(pl: &Value) -> Vec<Entry> {
    pl["jsonLd"][0]["itemListElement"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let url = jstr(v, &["url"]).or_else(|| jstr(v, &["@id"])).or_else(|| jstr(v, &["embedUrl"]))?;
            Some(Entry { url, title: jstr(v, &["name"]).map(|t| html_unescape(&t)), ..Default::default() })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Section(slug) => {
            let first = list_page(http, &slug, 1).await?;
            let count = jnum(&first, &["videoCount"]).unwrap_or(0.0) as u64;
            let mut entries = list_entries(&first);
            for p in 2..=count.div_ceil(PAGE_SIZE) {
                entries.extend(list_entries(&list_page(http, &slug, p).await?));
            }
            Ok(Extracted::Playlist(Playlist {
                id: slug,
                title: jstr(&first, &["title"]).unwrap_or_default(),
                extractor: "lefigaro:section".into(),
                webpage_url: url.to_string(),
                entries,
                ..Default::default()
            }))
        }
        Page::Video(page_url) => {
            let (final_url, html) = page(http, &page_url, "Le Figaro", &[]).await?;
            let id = jw_id(&html).ok_or_else(|| ExtractError::unavailable("Le Figaro: no video on this page"))?;
            let mut m = jw_media(http, &id, "lefigaro", &final_url).await?;
            let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject"));
            if let Some(t) = ld.as_ref().and_then(|v| jstr(v, &["name"])).or_else(|| meta(&html, &["og:title"])) {
                m.title = t;
            }
            if m.description.as_deref().is_none_or(|d| d.trim().is_empty()) {
                m.description = ld.as_ref().and_then(|v| jstr(v, &["description"])).or_else(|| meta(&html, &["og:description"]));
            }
            Ok(Extracted::Video(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            kind("https://video.lefigaro.fr/embed/figaro/video/intelligence-artificielle-faut-il-sen-mefier/"),
            Some(Page::Video("https://video.lefigaro.fr/figaro/video/intelligence-artificielle-faut-il-sen-mefier".into()))
        );
        assert!(matches!(
            kind("https://video.lefigaro.fr/figarotv/emission/la-philosophe-nathalie-sarthou-lajus-est-linvitee-du-figaro-live-20230217"),
            Some(Page::Video(_))
        ));
        assert_eq!(kind("https://video.lefigaro.fr/figaro/le-club-le-figaro-idees/"), Some(Page::Section("le-club-le-figaro-idees".into())));
        assert_eq!(kind("https://video.lefigaro.fr/figaro/factu/"), Some(Page::Section("factu".into())));
        assert!(matches!(kind("https://video.lefigaro.fr/figaro/intelligence-artificielle-faut-il-sen-mefier-20230124"), Some(Page::Video(_))));
        assert_eq!(kind("https://video.lefigaro.fr/figarotv/emission/dossier/le-club-le-figaro-idees"), Some(Page::Section("le-club-le-figaro-idees".into())));
        assert!(kind("https://www.lefigaro.fr/politique/x").is_none());
        assert!(kind("https://video.lefigaro.fr/").is_none());
    }

    #[test]
    fn player_token() {
        // {"provider":"jwplayer","videoId":"QJzqoNbf"}
        let html = r#"<flive-player widget-type="vod" source-token="eyJwcm92aWRlciI6Imp3cGxheWVyIiwidmlkZW9JZCI6IlFKenFvTmJmIn0="></flive-player>"#;
        assert_eq!(jw_id(html).as_deref(), Some("QJzqoNbf"));
        let nd = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"initialProps":{"pageData":{"playerData":{"videoId":"g9j7Eovo"}}}}}}</script>"#;
        assert_eq!(jw_id(nd).as_deref(), Some("g9j7Eovo"));
        let pl: Value = serde_json::from_str(r#"{"jsonLd":[{"itemListElement":[{"name":"A","url":"https://video.lefigaro.fr/figarotv/emission/a-1"}]}]}"#).unwrap();
        assert_eq!(list_entries(&pl)[0].url, "https://video.lefigaro.fr/figarotv/emission/a-1");
    }
}
