//! Toutiao (今日头条) videos (`www.toutiao.com/video/<n>/`). The page needs ByteDance's `ttwid` visitor cookie,
//! which the open registration endpoint hands out (as yt-dlp does, unless `--cookies` already carries one); the page's
//! `RENDER_DATA` then lists the MP4 renditions.

use super::common::{cap, cookie};
use crate::extract::util::{jnum, jstr, ju64};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://www\.toutiao\.com/video/(\d+)/?(?:[?#]|$)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// A fresh `ttwid` visitor cookie from ByteDance's registration endpoint.
async fn register_ttwid(http: &Http, aid: u32, service: &str) -> Option<String> {
    let body = json!({"aid": aid, "needFid": false, "region": "cn", "service": service, "union": true});
    let (_, cookies) = http.post_json_cookies("https://ttwid.bytedance.com/ttwid/union/register/", &body, &[]).await.ok()?;
    cookies.into_iter().find(|c| c.starts_with("ttwid="))
}

/// The `Cookie` header for a ByteDance page: the user's cookies, with a `ttwid` added when they have none.
pub async fn bytedance_cookie(http: &Http, page: &str, aid: u32, service: &str) -> Option<String> {
    if cookie(http, page, "ttwid").is_some() {
        return None;
    }
    let tt = register_ttwid(http, aid, service).await?;
    Some(match http.cookie_header(page) {
        Some(c) => format!("{c}; {tt}"),
        None => tt,
    })
}

/// The `RENDER_DATA` script (URL-encoded JSON).
fn render_data(page: &str) -> Option<Value> {
    let raw = cap(r#"(?s)<script[^>]*\bid=["']RENDER_DATA["'][^>]*>(.*?)</script>"#, page, "")?;
    let decoded: String = url::form_urlencoded::parse(format!("x={}", raw.trim().replace('+', "%2B")).as_bytes()).next()?.1.into_owned();
    serde_json::from_str(&decoded).ok()
}

fn formats(v: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (i, item) in v["videoPlayInfo"]["video_list"].as_array().into_iter().flatten().enumerate() {
        let Some(u) = jstr(item, &["main_url"]).filter(|u| u.starts_with("http")) else { continue };
        let m = &item["video_meta"];
        let id = jstr(m, &["definition"]).unwrap_or_else(|| i.to_string());
        let mut f = Format::http(&id, &u, &jstr(m, &["vtype"]).unwrap_or_else(|| "mp4".into()));
        f.width = jnum(m, &["vwidth"]).map(|x| x as u32);
        f.height = jnum(m, &["vheight"]).map(|x| x as u32);
        f.fps = jnum(m, &["fps"]);
        f.filesize = ju64(m, &["size"]);
        f.tbr = jnum(m, &["real_bitrate"]).or_else(|| jnum(m, &["bitrate"])).map(|b| b / 1000.0);
        f.vcodec = jstr(m, &["codec_type"]);
        f.acodec = jstr(m, &["audio_profile"]);
        f.asr = jnum(m, &["audio_sample_rate"]).map(|x| x as u32);
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_url = format!("https://www.toutiao.com/video/{id}/");
    let ck = bytedance_cookie(http, &page_url, 24, "www.toutiao.com").await;
    let headers: Vec<(&str, &str)> = ck.as_deref().map(|c| vec![("Cookie", c)]).unwrap_or_default();
    let (_, page) = http.get_text(&page_url, &headers).await?;
    let Some(data) = render_data(&page) else {
        if page.contains("_$jsvmprt") || page.contains("byted_acrawler") {
            return Err(ExtractError::blocked("toutiao.com"));
        }
        return Err(ExtractError::parse("Toutiao: no RENDER_DATA in the page"));
    };
    let v = &data["data"]["initialVideo"];
    let formats = formats(v);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Toutiao: this video has no playable file"));
    }
    let ts = jnum(v, &["publishTime"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "toutiao".into(),
        webpage_url: jstr(v, &["detailUrl"]).filter(|u| u.starts_with("http")).unwrap_or(page_url),
        uploader: jstr(v, &["userInfo", "name"]),
        uploader_id: jstr(v, &["userInfo", "userId"]),
        duration: jnum(v, &["videoPlayInfo", "video_duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        view_count: ju64(v, &["playCount"]),
        like_count: ju64(v, &["repinCount"]),
        thumbnail: jstr(v, &["poster"]).or_else(|| jstr(v, &["coverUrl"])).filter(|u| u.starts_with("http")),
        formats,
        http_headers: [("Referer".to_string(), "https://www.toutiao.com/".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_render_data() {
        assert_eq!(video_id("https://www.toutiao.com/video/7505382061495176511/").as_deref(), Some("7505382061495176511"));
        assert_eq!(video_id("https://www.toutiao.com/video/7479446610359878153").as_deref(), Some("7479446610359878153"));
        assert!(video_id("https://www.toutiao.com/video/7479446610359878153/extra").is_none());
        assert!(video_id("https://www.toutiao.com/article/7479446610359878153/").is_none());
        let page = r#"<script id="RENDER_DATA" type="application/json">%7B%22data%22%3A%7B%22initialVideo%22%3A%7B%22title%22%3A%22a%20b%2Bc%22%2C%22videoPlayInfo%22%3A%7B%22video_list%22%3A%5B%7B%22main_url%22%3A%22https%3A%2F%2Fv%2Fx%22%2C%22video_meta%22%3A%7B%22definition%22%3A%22720p%22%2C%22vheight%22%3A1280%7D%7D%5D%7D%7D%7D%7D</script>"#;
        let d = render_data(page).unwrap();
        let v = &d["data"]["initialVideo"];
        assert_eq!(jstr(v, &["title"]).as_deref(), Some("a b+c"));
        let f = formats(v);
        assert_eq!(f[0].format_id, "720p");
        assert_eq!(f[0].height, Some(1280));
    }
}
