//! TV Centre (tvc.ru). TVC: the player (`tvc.ru/video/iframe/id/<id>/...`) whose `video/json/id/<id>` answer lists
//! the MP4 files. TVCArticle: any other tvc.ru page (yt-dlp claims them all): its `og:video` player, a player
//! iframe in the page, or, for news (`/news/<id>`, `/news/show/id/<id>`), the site's own `api/news/<id>` record,
//! which names the article's videos.

use super::common::search;
use crate::extract::util::{html_title, meta, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Player(String),
    Article,
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || !matches!(u.host_str()?, "tvc.ru" | "www.tvc.ru") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [v, i, k, id, ..] if v == "video" && i == "iframe" && k == "id" => {
            (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| Kind::Player(id.clone()))
        }
        [v, i, k, ..] if v == "video" && i == "iframe" && k == "id" => None,
        [] => None,
        _ => Some(Kind::Article),
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// A news article's id (`/news/<id>`, `/news/show/id/<id>`).
fn news_id(url: &str) -> Option<String> {
    let p = path_parts(url);
    let id = match p.as_slice() {
        [n, id] if n == "news" => id.clone(),
        [n, s, i, id, ..] if n == "news" && s == "show" && i == "id" => id.clone(),
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then_some(id)
}

fn player_formats(v: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = v["path"]["quality"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let u = q["url"].as_str().filter(|u| u.starts_with("http"))?;
            let id = search(u, &[r"cdnvideo/([^/]+?)(?:-[^/]+?)?/"]).unwrap_or_else(|| "mp4".into());
            let num = |k: &str| q[k].as_u64().or_else(|| q[k].as_str().and_then(|s| s.parse().ok()));
            let mut f = Format::http(&id, u, "mp4");
            f.width = num("width").map(|n| n as u32);
            f.height = num("height").map(|n| n as u32);
            f.tbr = num("bitrate").map(|n| n as f64);
            Some(f)
        })
        .collect();
    out.sort_by_key(|f| f.height.unwrap_or(0));
    out
}

async fn player(http: &Http, id: &str, page: &str) -> Result<Media> {
    let v = http.get_json(&format!("http://www.tvc.ru/video/json/id/{id}"), &[]).await?;
    let formats = player_formats(&v);
    if formats.is_empty() {
        let msg = v["message"].as_str().filter(|m| *m != "OK").unwrap_or("no video files");
        return Err(ExtractError::unavailable(format!("TVC: {msg}")));
    }
    let num = |k: &str| v[k].as_f64().or_else(|| v[k].as_str().and_then(|s| s.parse().ok()));
    Ok(Media {
        id: id.to_string(),
        title: v["title"].as_str().filter(|t| !t.trim().is_empty()).map(str::to_string).unwrap_or_else(|| format!("TVC video #{id}")),
        extractor: "TVC".into(),
        webpage_url: page.to_string(),
        thumbnail: v["picture"].as_str().map(str::to_string),
        duration: num("duration"),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Player(id) => Ok(Extracted::Video(player(http, &id, url).await?)),
        Kind::Article => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let mut vid = meta(&html, &["og:video", "og:video:url"]).and_then(|u| match kind(&u) {
                Some(Kind::Player(id)) => Some(id),
                _ => None,
            });
            if vid.is_none() {
                vid = search(&html, &[r#"tvc\.ru/video/iframe/id/(\d+)"#]);
            }
            if vid.is_none() {
                if let Some(nid) = news_id(&page_url).or_else(|| news_id(url)) {
                    let n = http.get_json(&format!("https://www.tvc.ru/api/news/{nid}"), &[]).await?;
                    vid = n["videos"][0]["id"].as_u64().map(|i| i.to_string());
                }
            }
            let id = vid.ok_or_else(|| ExtractError::unavailable("TVC: this page has no video"))?;
            let mut m = player(http, &id, &page_url).await?;
            if let Some(t) = meta(&html, &["og:title"]).or_else(|| html_title(&html)) {
                m.title = t;
            }
            m.description = meta(&html, &["og:description", "description"]).map(|d| d.replace('\u{a0}', " ").replace("&nbsp;", " "));
            m.thumbnail = meta(&html, &["og:image"]).or(m.thumbnail);
            Ok(Extracted::Video(m))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_files() {
        assert_eq!(
            kind("http://www.tvc.ru/video/iframe/id/74622/isPlay/false/id_stat/channel/?acc_video_id=/channel/brand/id/17/show/episodes/episode_id/39702"),
            Some(Kind::Player("74622".into()))
        );
        assert_eq!(kind("http://www.tvc.ru/channel/brand/id/29/show/episodes/episode_id/39702/"), Some(Kind::Article));
        assert_eq!(kind("http://www.tvc.ru/news/show/id/69944"), Some(Kind::Article));
        assert!(!matches("https://www.tvc.ru/"));
        assert_eq!(news_id("http://www.tvc.ru/news/show/id/69944").as_deref(), Some("69944"));
        assert_eq!(news_id("http://www.tvc.ru/news/69944").as_deref(), Some("69944"));
        let v = json!({"path": {"quality": [
            {"url": "https://tvccdn4.cdnvideo.ru/_cdn_auth/mp4_cdnvideo/high-wide/074/622.mp4?id=74622", "width": "704", "height": "396", "bitrate": "1296"},
            {"url": "https://tvccdn4.cdnvideo.ru/_cdn_auth/mp4_cdnvideo/low-wide/074/622.mp4?id=74622", "width": "448", "height": "252", "bitrate": "448"}]}});
        let f = player_formats(&v);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].height), ("low", Some(252)));
        assert_eq!(f[1].tbr, Some(1296.0));
    }
}
