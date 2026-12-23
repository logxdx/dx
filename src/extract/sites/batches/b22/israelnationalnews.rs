//! Israel National News articles (`israelnationalnews.com/news/<id>`), as yt-dlp's IsraelNationalNews: the article's
//! YouTube embeds, as a playlist. The site's old item API (`Generic/NewAPI/Item`) is tried first; it now answers 404,
//! so the page's VideoObject JSON-LD embeds are the fallback.

use super::common::rx;
use crate::extract::util::{json_ld, jstr};
use crate::extract::{ExtractError, Extracted, Http, Playlist, Entry, Result};
use serde_json::Value;

fn id(url: &str) -> Option<String> {
    rx(r"^https?://(?:www\.)?israelnationalnews\.com/news/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    id(url).is_some()
}

/// `Content2[].content[].attrs.src` of the item API.
fn api_srcs(v: &Value) -> Vec<String> {
    v.get("Content2")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("content").and_then(|a| a.as_array()))
        .flatten()
        .filter_map(|c| jstr(c, &["attrs", "src"]))
        .collect()
}

/// The YouTube watch link of an embed link.
fn youtube_link(src: &str) -> Option<String> {
    let id = rx(r"(?:youtube(?:-nocookie)?\.com/(?:embed/|watch\?v=|v/)|youtu\.be/)([\w-]{11})").captures(src)?[1].to_string();
    Some(format!("https://www.youtube.com/watch?v={id}"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut links: Vec<String> = Vec::new();
    let mut title = None;
    if let Ok(v) = http.get_json(&format!("https://www.israelnationalnews.com/Generic/NewAPI/Item?type=0&Item={id}"), &[]).await {
        links = api_srcs(&v).iter().filter_map(|s| youtube_link(s)).collect();
        title = jstr(&v, &["Title"]);
    }
    if links.is_empty() {
        let (_, page) = http.get_text(url, &[]).await?;
        for ld in json_ld(&page) {
            let items: Vec<&Value> = match ld.get("@graph").and_then(|g| g.as_array()) {
                Some(g) => g.iter().collect(),
                None => vec![&ld],
            };
            for it in items {
                if it.get("@type").and_then(|t| t.as_str()) == Some("VideoObject") {
                    for k in ["embedUrl", "contentUrl"] {
                        if let Some(l) = jstr(it, &[k]).and_then(|s| youtube_link(&s)) {
                            links.push(l);
                        }
                    }
                }
            }
        }
        title = title.or_else(|| crate::extract::util::meta(&page, &["og:title"]));
    }
    let mut seen = std::collections::HashSet::new();
    links.retain(|l| seen.insert(l.clone()));
    if links.is_empty() {
        return Err(ExtractError::unavailable("Israel National News: this article does not have any videos"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: title.unwrap_or(id),
        extractor: "israelnationalnews".into(),
        webpage_url: url.to_string(),
        entries: links.into_iter().map(|url| Entry { url, ..Default::default() }).collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(id("https://www.israelnationalnews.com/news/354520").as_deref(), Some("354520"));
        assert!(!matches("https://www.israelnationalnews.com/"));
        let v: Value = serde_json::json!({"Content2": [{"content": [{"attrs": {"src": "https://www.youtube.com/embed/jA84wQhVvg8"}}]}]});
        assert_eq!(api_srcs(&v), vec!["https://www.youtube.com/embed/jA84wQhVvg8"]);
        assert_eq!(youtube_link("https://www.youtube.com/embed/jA84wQhVvg8").as_deref(), Some("https://www.youtube.com/watch?v=jA84wQhVvg8"));
    }
}
