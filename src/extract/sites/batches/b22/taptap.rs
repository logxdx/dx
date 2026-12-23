//! TapTap (China `taptap.cn`, international `taptap.io`), as yt-dlp's TapTap extractors: an app page
//! (`/app/<id>`), a moment (`taptap.cn/moment/<id>`) or a post (`taptap.io/post/<id>`) lists video ids; the
//! video-resource API turns each into a signed HLS master (the H.265 master carries the H.264 variants too).
//! One video comes back as that video; several as a playlist whose entries are `<page>#dx-item=<video id>`.

use super::common::{clean_html, rx, split_item, uuid4};
use crate::extract::util::{date_from_unix, enc, jpath, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Moment,
    App,
    AppIntl,
    PostIntl,
}

fn kind(url: &str) -> Option<(Kind, String)> {
    let (base, _) = split_item(url);
    for (k, re) in [
        (Kind::Moment, r"^https?://www\.taptap\.cn/moment/(\d+)"),
        (Kind::App, r"^https?://www\.taptap\.cn/app/(\d+)"),
        (Kind::AppIntl, r"^https?://www\.taptap\.io/app/(\d+)"),
        (Kind::PostIntl, r"^https?://www\.taptap\.io/post/(\d+)"),
    ] {
        if let Some(c) = rx(re).captures(base) {
            return Some((k, c[1].to_string()));
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn intl(k: Kind) -> bool {
    matches!(k, Kind::AppIntl | Kind::PostIntl)
}

fn x_ua(k: Kind) -> String {
    let uid = uuid4();
    if intl(k) {
        format!("V=1&PN=WebAppIntl2&LANG=zh_TW&VN_CODE=115&VN=0.1.0&LOC=CN&PLT=PC&DS=Android&UID={uid}&CURR=&DT=PC&OS=Windows&OSV=NT%208.0.0")
    } else {
        format!("V=1&PN=WebApp&LANG=zh_CN&VN_CODE=102&LOC=CN&PLT=PC&DS=Android&UID={uid}&OS=Windows&OSV=10&DT=PC")
    }
}

async fn api(http: &Http, k: Kind, url: &str) -> Result<Value> {
    let sep = if url.contains('?') { '&' } else { '?' };
    let v = http.get_json(&format!("{url}{sep}X-UA={}", enc(&x_ua(k))), &[]).await?;
    v.get("data").filter(|d| !d.is_null()).cloned().ok_or_else(|| {
        let msg = jstr(&v, &["data", "msg"]).or_else(|| jstr(&v, &["msg"])).unwrap_or_else(|| "no data".into());
        ExtractError::unavailable(format!("TapTap: {msg}"))
    })
}

fn host(k: Kind) -> &'static str {
    if intl(k) {
        "https://www.taptap.io"
    } else {
        "https://www.taptap.cn"
    }
}

/// The details object and the video ids it lists.
fn ids_and_meta(k: Kind, data: &Value) -> (Value, Vec<String>) {
    let d = match k {
        Kind::AppIntl => data.get("app").cloned().unwrap_or(Value::Null),
        Kind::PostIntl => data.get("post").cloned().unwrap_or(Value::Null),
        _ => data.clone(),
    };
    let id_of = |v: &Value| v.get("video_id").and_then(|i| i.as_u64().map(|n| n.to_string()).or_else(|| i.as_str().map(str::to_string)));
    let list = |root: &Value, keys: &[&str]| -> Vec<String> {
        keys.iter().flat_map(|k| root.get(*k).and_then(|a| a.as_array()).cloned().unwrap_or_default()).filter_map(|v| id_of(&v)).collect()
    };
    let mut ids = match k {
        Kind::Moment => {
            let topic = jpath(&d, &["moment", "topic"]).cloned().unwrap_or(Value::Null);
            let mut v = list(&topic, &["videos"]);
            v.extend(topic.get("pin_video").and_then(id_of));
            v
        }
        Kind::PostIntl => {
            let mut v = list(&d, &["videos"]);
            v.extend(d.get("pin_video").and_then(id_of));
            v
        }
        _ => list(&d, &["app_videos", "videos"]),
    };
    let mut seen = std::collections::HashSet::new();
    ids.retain(|i| seen.insert(i.clone()));
    (d, ids)
}

/// (title, description, uploader, uploader id, timestamp) of the details object.
fn meta(k: Kind, d: &Value) -> (Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>) {
    let num = |v: Option<&Value>| v.and_then(|x| x.as_i64().or_else(|| x.as_str()?.parse().ok()));
    let idstr = |v: Option<&Value>| v.and_then(|x| x.as_u64().map(|n| n.to_string()).or_else(|| x.as_str().map(str::to_string)));
    match k {
        Kind::Moment => {
            let m = d.get("moment").cloned().unwrap_or(Value::Null);
            (
                jstr(&m, &["topic", "title"]),
                jstr(&m, &["topic", "summary"]),
                jstr(&m, &["author", "user", "name"]),
                idstr(jpath(&m, &["author", "user", "id"])),
                num(m.get("created_time")),
            )
        }
        Kind::PostIntl => (
            jstr(d, &["title"]),
            jstr(d, &["list_fields", "summary"]),
            jstr(d, &["user", "name"]),
            idstr(jpath(d, &["user", "id"])),
            num(d.get("published_time")),
        ),
        _ => (jstr(d, &["title"]), jstr(d, &["description", "text"]).map(|t| clean_html(&t)), None, None, None),
    }
}

async fn video(http: &Http, k: Kind, vid: &str, page_url: &str, d: &Value) -> Result<Media> {
    let data = api(http, k, &format!("{}/webapiv2/video-resource/v1/multi-get?video_ids={vid}", host(k))).await?;
    let v = jpath(&data, &["list"]).and_then(|l| l.as_array()).and_then(|l| l.first()).cloned()
        .ok_or_else(|| ExtractError::unavailable("TapTap: the video is gone"))?;
    let m3u8 = jstr(&v, &["play_url", "url_h265"]).or_else(|| jstr(&v, &["play_url", "url"]))
        .ok_or_else(|| ExtractError::unavailable("TapTap: the video has no stream"))?;
    let (title, description, uploader, uploader_id, ts) = meta(k, d);
    Ok(Media {
        id: vid.to_string(),
        title: title.unwrap_or_else(|| vid.to_string()),
        extractor: "taptap".into(),
        webpage_url: page_url.to_string(),
        description,
        uploader,
        uploader_id,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jpath(&v, &["info", "duration"]).and_then(|x| x.as_f64()),
        thumbnail: jstr(&v, &["thumbnail", "original_url"]).or_else(|| jstr(&v, &["thumbnail", "url"])),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (k, id) = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (base, item) = split_item(url);
    let info_url = match k {
        Kind::Moment => format!("https://www.taptap.cn/webapiv2/moment/v3/detail?id={id}"),
        Kind::App => format!("https://www.taptap.cn/webapiv2/app/v4/detail?id={id}"),
        Kind::AppIntl => format!("https://www.taptap.io/webapiv2/i/app/v5/detail?id={id}"),
        Kind::PostIntl => format!("https://www.taptap.io/webapiv2/creation/post/v1/detail?id_str={id}"),
    };
    let data = api(http, k, &info_url).await?;
    let (d, ids) = ids_and_meta(k, &data);
    if let Some(vid) = item {
        return Ok(Extracted::Video(video(http, k, vid, base, &d).await?));
    }
    match ids.len() {
        0 => Err(ExtractError::unavailable("TapTap: this page has no videos")),
        1 => Ok(Extracted::Video(video(http, k, &ids[0], base, &d).await?)),
        _ => {
            let title = meta(k, &d).0;
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: title.clone().unwrap_or(id),
                extractor: "taptap".into(),
                webpage_url: base.to_string(),
                entries: ids
                    .iter()
                    .map(|v| Entry { url: format!("{base}#dx-item={v}"), id: Some(v.clone()), title: title.clone(), ..Default::default() })
                    .collect(),
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.taptap.cn/moment/194618230982052443"), Some((Kind::Moment, "194618230982052443".into())));
        assert_eq!(kind("https://www.taptap.cn/app/168332"), Some((Kind::App, "168332".into())));
        assert_eq!(kind("https://www.taptap.io/app/233287"), Some((Kind::AppIntl, "233287".into())));
        assert_eq!(kind("https://www.taptap.io/post/571785#dx-item=1"), Some((Kind::PostIntl, "571785".into())));
        assert!(!matches("https://www.taptap.cn/"));
    }

    #[test]
    fn ids() {
        let m = json!({"moment": {"topic": {"title": "t", "videos": [{"video_id": 2202584}], "pin_video": {"video_id": 2202584}}}});
        assert_eq!(ids_and_meta(Kind::Moment, &m).1, vec!["2202584"]);
        let a = json!({"app": {"title": "R6", "app_videos": [{"video_id": 1}, {"x": 2}], "videos": [{"video_id": 3}]}});
        assert_eq!(ids_and_meta(Kind::AppIntl, &a).1, vec!["1", "3"]);
        let p = json!({"post": {"videos": [], "pin_video": {"video_id": 2149491903u64}}});
        assert_eq!(ids_and_meta(Kind::PostIntl, &p).1, vec!["2149491903"]);
    }
}
