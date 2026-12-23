//! 1News (`1news.co.nz/<yyyy>/<mm>/<dd>/<slug>/`, also `onenews.co.nz`): the article's Arc `Fusion.globalContent`
//! lists its videos, Brightcove players and YouTube embeds, returned as a playlist for dx's own extractors.

use super::common::cap;
use crate::extract::util::{json_after, jstr, meta};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;

fn slug(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?(?:1|one)news\.co\.nz/\d+/\d+/\d+/([^/?#&]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The article's videos: Brightcove player links and YouTube watch links.
fn entries(content: &Value) -> Vec<Entry> {
    let mut out = Vec::new();
    for item in content["content_elements"].as_array().into_iter().flatten() {
        match item["subtype"].as_str() {
            Some("video") => {
                let cfg = &item["embed"]["config"];
                let Some(vid) = jstr(cfg, &["brightcoveVideoId"]).filter(|v| !v.is_empty()) else { continue };
                let acct = jstr(cfg, &["brightcoveAccount"]).filter(|a| !a.is_empty()).unwrap_or_else(|| "963482464001".into());
                out.push(Entry {
                    url: format!("http://players.brightcove.net/{acct}/0xpHIR6IB_default/index.html?videoId={vid}"),
                    id: Some(vid),
                    title: jstr(cfg, &["title"]).or_else(|| jstr(item, &["headlines", "basic"])),
                    ..Default::default()
                });
            }
            Some("youtube") => {
                let Some(v) = jstr(item, &["referent", "id"]).or_else(|| jstr(item, &["raw_oembed", "_id"])) else { continue };
                let url = if v.starts_with("http") { v.clone() } else { format!("https://www.youtube.com/watch?v={v}") };
                out.push(Entry { url, ..Default::default() });
            }
            _ => {}
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let content = json_after(&html, "Fusion.globalContent=")
        .or_else(|| json_after(&html, "Fusion.globalContent ="))
        .ok_or_else(|| ExtractError::parse("1News: no article data on this page"))?;
    let entries = entries(&content);
    if entries.is_empty() {
        return Err(ExtractError::unavailable("1News: this article does not have a video"));
    }
    let title = jstr(&content, &["headlines", "basic"]).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone());
    Ok(Extracted::Playlist(Playlist {
        id,
        title,
        extractor: "1News".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_entries() {
        assert_eq!(
            slug("https://www.1news.co.nz/2022/09/29/cows-painted-green-on-parliament-lawn-in-climate-protest/").as_deref(),
            Some("cows-painted-green-on-parliament-lawn-in-climate-protest")
        );
        assert!(matches("https://www.onenews.co.nz/2022/09/29/cows/"));
        assert!(!matches("https://www.1news.co.nz/news/"));
        let c = serde_json::json!({"content_elements": [
            {"subtype": "video", "embed": {"config": {"brightcoveVideoId": "6312993358112"}}},
            {"subtype": "youtube", "referent": {"id": "s4wEB9neTfU"}},
            {"type": "text"}
        ]});
        let e = entries(&c);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].url, "http://players.brightcove.net/963482464001/0xpHIR6IB_default/index.html?videoId=6312993358112");
        assert_eq!(e[1].url, "https://www.youtube.com/watch?v=s4wEB9neTfU");
    }
}
