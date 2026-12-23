//! Likee videos (`likee.video/@<user>/video/<id>`, `likee.video/v/<short>`) and a user's videos
//! (`likee.video/@<user>`), as yt-dlp's Likee extractors: the page's `window.data` blob, and the getUserVideo API
//! for a user's list. Likee sends a missing video (and every page in countries where it is banned) to `/notfound`.

use super::common::{js_object_after, media, rx};
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::{json, Value};

const API_USER_VIDEOS: &str = "https://api.like-video.com/likee-activity-flow-micro/videoApi/getUserVideo";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    User(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "likee.video" {
        return None;
    }
    let p = path_parts(url);
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    match p.as_slice() {
        [_, v, id] if v == "video" && word(id) => Some(Kind::Video(id.clone())),
        [v, id] if v == "v" && word(id) => Some(Kind::Video(id.clone())),
        // yt-dlp's LikeeUser takes any one-segment path that ends the link; users are spelled `@name`.
        [user] if user.starts_with('@') && url.split(['?', '#']).next().is_some_and(|u| u.trim_end_matches('/').ends_with(user.as_str())) => {
            Some(Kind::User(user.clone()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn window_data(http: &Http, url: &str) -> Result<Value> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/notfound") {
        return Err(ExtractError::unavailable("Likee: not found (deleted, or Likee is not available in your country)"));
    }
    js_object_after(&html, &rx(r"window\.data\s*=")).ok_or_else(|| ExtractError::parse("Likee: no video data on the page"))
}

fn video_formats(info: &Value) -> Vec<Format> {
    let Some(u) = jstr(info, &["video_url"]).or_else(|| jstr(info, &["originVideoInfo", "video_url"])) else { return Vec::new() };
    let (w, h) = (ju64(info, &["video_width"]).map(|x| x as u32), ju64(info, &["video_height"]).map(|x| x as u32));
    let mut a = Format::http("mp4-with-watermark", &u, "mp4");
    let mut b = Format::http("mp4-without-watermark", &u.replace("_4", ""), "mp4");
    for f in [&mut a, &mut b] {
        f.width = w;
        f.height = h;
    }
    b.preference = Some(1);
    vec![a, b]
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(id) => {
            let info = window_data(http, url).await?;
            let formats = video_formats(&info);
            if formats.is_empty() {
                return Err(ExtractError::unavailable("Likee: this video was deleted"));
            }
            let title = jstr(&info, &["msgText"]).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| id.clone());
            let mut m = media("likee", &id, &title, url);
            m.formats = formats;
            m.view_count = ju64(&info, &["video_count"]);
            m.like_count = ju64(&info, &["likeCount"]);
            m.uploader = jstr(&info, &["nick_name"]);
            m.uploader_id = jstr(&info, &["likeeId"]);
            m.timestamp = jstr(&info, &["uploadDate"]).and_then(|t| unix_from_iso(&t));
            m.upload_date = m.timestamp.map(date_from_unix);
            m.duration = jnum(&info, &["option_data", "dur"]);
            m.thumbnail = jstr(&info, &["image2"]).or_else(|| jstr(&info, &["image1"]));
            Ok(Extracted::Video(m))
        }
        Kind::User(user) => {
            let info = window_data(http, &format!("https://likee.video/{user}")).await?;
            let uid = jstr(&info, &["userinfo", "uid"]).ok_or_else(|| ExtractError::unavailable("Likee: no such user"))?;
            let mut entries = Vec::new();
            let mut last = String::new();
            for _ in 0..200 {
                let body = json!({"uid": uid, "count": 50, "lastPostId": last, "tabType": 0});
                let d = http.post_json(API_USER_VIDEOS, &body, &[]).await?;
                let items = d["data"]["videoList"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    break;
                }
                for it in &items {
                    let Some(pid) = jstr(it, &["postId"]) else { continue };
                    last = pid.clone();
                    entries.push(Entry {
                        url: format!("https://likee.video/{user}/video/{pid}"),
                        id: Some(pid),
                        title: jstr(it, &["msgText"]),
                        ..Default::default()
                    });
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: uid,
                title: jstr(&info, &["userinfo", "user_name"]).unwrap_or(user.clone()),
                extractor: "likee:user".into(),
                webpage_url: format!("https://likee.video/{user}"),
                uploader: jstr(&info, &["userinfo", "nick_name"]),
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
        assert_eq!(kind("https://likee.video/@huynh_hong_quan_/video/7093444807096327263"), Some(Kind::Video("7093444807096327263".into())));
        assert_eq!(kind("https://www.likee.video/@649222262/video/7093167848050058862"), Some(Kind::Video("7093167848050058862".into())));
        assert_eq!(kind("https://likee.video/v/k6QcOp"), Some(Kind::Video("k6QcOp".into())));
        assert_eq!(kind("https://likee.video/@fernanda_rivasg"), Some(Kind::User("@fernanda_rivasg".into())));
        assert_eq!(kind("https://likee.video/@may_hmoob/"), Some(Kind::User("@may_hmoob".into())));
        assert_eq!(kind("https://likee.video/notfound"), None);
    }

    #[test]
    fn formats() {
        let f = video_formats(&serde_json::json!({"video_url": "https://v/x_4.mp4", "video_width": 720, "video_height": 1280}));
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].url, "https://v/x.mp4");
        assert_eq!(f[1].height, Some(1280));
    }
}
