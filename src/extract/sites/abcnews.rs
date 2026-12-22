//! ABC News (US): video pages (`abcnews.com/video/<id>`, `abcnews.go.com/<Section>/video/<slug>-<id>`, the
//! `video/embed?id=` player) through the site's Akamai AMP item feed, and story pages
//! (`.../<slug>/story?id=<id>`), whose featured video goes the same way.

use crate::extract::sites::amp;
use crate::extract::util::{find_values, host, json_after, jstr, meta, path_parts, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};

enum Page {
    Video(String),
    Story(String),
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn is_id(s: &str) -> bool {
    s.len() >= 5 && s.chars().all(|c| c.is_ascii_digit())
}

fn page(url: &str) -> Option<Page> {
    if !matches!(host(url).as_str(), "abcnews.go.com" | "abcnews.com" | "fivethirtyeight.abcnews.go.com") {
        return None;
    }
    let p = path_parts(url);
    let last = p.last()?.as_str();
    if last == "story" {
        return query_param(url, "id").filter(|i| is_id(i)).map(Page::Story);
    }
    let vi = p.iter().position(|s| s.eq_ignore_ascii_case("video"))?;
    let next = p.get(vi + 1)?.as_str();
    if matches!(next, "embed" | "itemfeed") {
        // `/video/embed?id=<id>`, and fivethirtyeight's `/video/embed/<n>/<id>`.
        return query_param(url, "id").or_else(|| p.last().cloned()).filter(|i| is_id(i)).map(Page::Video);
    }
    // `/video/<id>` or `/video/<slug>-<id>`.
    let id = next.rsplit('-').next()?;
    is_id(id).then(|| Page::Video(id.to_string()))
}

async fn video(http: &Http, id: &str) -> Result<Extracted> {
    let (_, text) = http.get_text(&format!("https://abcnews.go.com/video/itemfeed?id={id}"), &[]).await?;
    let feed = amp::strip_jsonp(&text).ok_or_else(|| ExtractError::parse("ABC News: the video feed isn't JSON"))?;
    let m = amp::media_from(&feed, id, "abcnews:video", &format!("https://abcnews.com/video/{id}/"))?;
    Ok(Extracted::Video(m))
}

/// The ids of the videos a story page features, in page order.
fn story_videos(html: &str) -> Vec<String> {
    let Some(data) = json_after(html, "window['__abcnews__']=").or_else(|| json_after(html, "window[\"__abcnews__\"]=")) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    find_values(&data, "featuredVideo", &mut found);
    let mut ids: Vec<String> = Vec::new();
    for v in found {
        if let Some(id) = jstr(v, &["id"]).filter(|i| is_id(i)) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Video(id) => video(http, &id).await,
        Page::Story(story) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let ids = story_videos(&html);
            match ids.as_slice() {
                [] => Err(ExtractError::unavailable("ABC News: this story has no video")),
                [one] => video(http, one).await,
                _ => Ok(Extracted::Playlist(Playlist {
                    id: story,
                    title: meta(&html, &["og:title"]).unwrap_or_default(),
                    extractor: "abcnews".into(),
                    webpage_url: page_url,
                    uploader: None,
                    entries: ids
                        .into_iter()
                        .map(|id| Entry { url: format!("https://abcnews.com/video/{id}/"), id: Some(id), ..Default::default() })
                        .collect(),
                })),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vid(u: &str) -> Option<String> {
        match page(u)? {
            Page::Video(i) => Some(i),
            Page::Story(_) => None,
        }
    }

    #[test]
    fn links_and_story_data() {
        assert_eq!(vid("https://abcnews.com/video/139105993/").as_deref(), Some("139105993"));
        assert_eq!(vid("http://abcnews.go.com/ThisWeek/video/week-exclusive-irans-foreign-minister-zarif-20411932").as_deref(), Some("20411932"));
        assert_eq!(vid("http://abcnews.go.com/video/embed?id=46979033").as_deref(), Some("46979033"));
        assert!(matches!(page("https://abcnews.com/Business/x-y/story?id=139101243"), Some(Page::Story(s)) if s == "139101243"));
        assert!(page("https://abcnews.com/Business").is_none());
        let html = r#"<script>window['__abcnews__']={"page":{"content":{"story":{"story":{"featuredVideo":{"id":"138636250","type":"video"}},
            "data":{"x":[{"featuredVideo":{"id":"138636250"}},{"featuredVideo":{"id":"138636999"}}]}}}}};</script>"#;
        assert_eq!(story_videos(html), vec!["138636250", "138636999"]);
    }
}
