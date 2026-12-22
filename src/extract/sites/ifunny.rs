//! iFunny videos and GIFs (`ifunny.co/video/<id>`, `/gif/<id>`, also `/video/<title-slug>-<id>`): the page's
//! `window.__INITIAL_STATE__` names the file and its author.

use crate::extract::util::{date_from_unix, host, jnum, jstr, json_after, meta, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn post_ref(url: &str) -> Option<(String, String)> {
    if host(url) != "ifunny.co" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [kind, slug] if kind == "video" || kind == "gif" => {
            let id = slug.rsplit('-').next()?.to_string();
            (id.len() >= 6 && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| (kind.clone(), slug.clone()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    post_ref(url).is_some()
}

/// The post in the page state whose link is `slug`'s, or else the first one.
fn post_in<'a>(state: &'a Value, slug: &str) -> Option<&'a Value> {
    let items = state["feed"]["items"].as_array()?;
    let id = slug.rsplit('-').next().unwrap_or(slug);
    items.iter().find(|i| jstr(i, &["id"]).as_deref() == Some(id)).or_else(|| items.first())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, slug) = post_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://ifunny.co/{kind}/{slug}");
    let (_, html) = http.get_text(&page, &[]).await?;
    let state = json_after(&html, "window.__INITIAL_STATE__").unwrap_or(Value::Null);
    let post = post_in(&state, &slug).cloned().unwrap_or(Value::Null);
    let src = jstr(&post, &["url"])
        .filter(|u| matches!(url_ext(u).as_deref(), Some("mp4" | "gif" | "webm")))
        .or_else(|| meta(&html, &["og:video:url", "og:video"]))
        .ok_or_else(|| ExtractError::unavailable("iFunny: this post was removed, or is not a video or GIF"))?;
    let id = jstr(&post, &["id"]).unwrap_or_else(|| slug.rsplit('-').next().unwrap_or(&slug).to_string());
    let ext = url_ext(&src).unwrap_or_else(|| "mp4".into());
    let mut f = Format::http(&ext, &src, &ext);
    f.width = jnum(&post, &["size", "w"]).map(|x| x as u32);
    f.height = jnum(&post, &["size", "h"]).map(|x| x as u32);
    if kind == "gif" || ext == "gif" {
        f.acodec = Some("none".into());
    }
    let tags: Vec<String> = post["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
    let ts = jnum(&post, &["published"]).or_else(|| jnum(&post, &["created"])).map(|t| t as i64);
    let title = jstr(&post, &["description"])
        .filter(|d| !d.trim().is_empty())
        .and_then(|d| crate::extract::util::title_from_text(&d, 80))
        .or_else(|| jstr(&post, &["fixedTitle"]))
        .or_else(|| meta(&html, &["og:title"]))
        .unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "ifunny".into(),
        webpage_url: jstr(&post, &["canonical"]).unwrap_or(page),
        uploader: jstr(&post, &["creator", "nick"]),
        uploader_id: jstr(&post, &["creator", "id"]),
        description: jstr(&post, &["description"]).filter(|d| !d.trim().is_empty()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: jnum(&post, &["smiles"]).map(|x| x as u64),
        thumbnail: jstr(&post, &["screen"]).or_else(|| meta(&html, &["og:image"])),
        tags,
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(post_ref("https://ifunny.co/video/uTtcUatuD"), Some(("video".into(), "uTtcUatuD".into())));
        assert!(matches("https://ifunny.co/video/winter-wonderland-ella-fitzgerald-santa-baby-2006-25-days-of-HMLkLXuuD"));
        assert!(matches("https://ifunny.co/gif/some-gif-title-AbCdEf123"));
        assert!(!matches("https://ifunny.co/picture/abcdefg12"));
        assert!(!matches("https://ifunny.co/user/someone"));
    }

    #[test]
    fn picks_the_post() {
        let state = json!({"feed": {"items": [{"id": "other1234"}, {"id": "HMLkLXuuD", "url": "https://img/x.mp4"}]}});
        assert_eq!(post_in(&state, "winter-wonderland-HMLkLXuuD").unwrap()["url"], "https://img/x.mp4");
        assert_eq!(post_in(&state, "nothere99").unwrap()["id"], "other1234");
    }
}
