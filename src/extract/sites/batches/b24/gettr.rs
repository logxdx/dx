//! GETTR: a post's video (`gettr.com/post/<id>`), its shared link or quoted post (handed on), and live streams and
//! their recordings (`gettr.com/streaming/<id>`).

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, meta, path_parts, title_from_text, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::{json, Value};

const MEDIA: &str = "https://media.gettr.com/";

#[derive(Debug, PartialEq)]
enum Kind {
    Post(String),
    Stream(String),
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "gettr.com" {
        return None;
    }
    let p = path_parts(url);
    let id_ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    match p.as_slice() {
        [k, id, ..] if k == "post" && id_ok(id) => Some(Kind::Post(id.clone())),
        [k, id, ..] if k == "streaming" && id_ok(id) => Some(Kind::Stream(id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn result(v: Value, what: &str) -> Result<Value> {
    if v["rc"].as_str().is_some_and(|rc| rc != "OK") {
        return Err(ExtractError::unavailable(format!("GETTR: {what} is unavailable ({})", jstr(&v, &["error", "emsg"]).unwrap_or_default())));
    }
    Ok(v["result"].clone())
}

fn post_media(api: &Value, id: &str, page_desc: Option<String>) -> Option<Media> {
    let d = &api["data"];
    let vid = jstr(d, &["vid"]);
    let ovid = jstr(d, &["ovid"]);
    if vid.is_none() && ovid.is_none() {
        return None;
    }
    let uid = jstr(d, &["uid"]).unwrap_or_default();
    let user = &api["aux"]["uinf"][uid.as_str()];
    let text = jstr(d, &["txt"]).or(page_desc);
    let uploader = jstr(user, &["nickname"]);
    // The post's first line (the whole text stays in the description).
    let head = text.as_deref().and_then(|t| title_from_text(t, 100));
    let title = match (&uploader, &head) {
        (Some(u), Some(t)) => format!("{u} - {t}"),
        (None, Some(t)) => t.clone(),
        (Some(u), None) => format!("{u} - {id}"),
        _ => id.to_string(),
    };
    let mut formats = Vec::new();
    if let Some(v) = vid {
        formats.push(Format::hls("hls", &url_join(MEDIA, &v)));
    }
    if let Some(o) = ovid {
        let mut f = Format::http("ovid", &url_join(MEDIA, &o), "mp4");
        f.width = ju64(d, &["vid_wid"]).map(|n| n as u32);
        f.height = ju64(d, &["vid_hgt"]).map(|n| n as u32);
        formats.push(f);
    }
    let ts = jnum(d, &["cdate"]).or_else(|| jnum(d, &["udate"])).map(|ms| (ms / 1000.0) as i64);
    Some(Media {
        id: id.to_string(),
        title,
        extractor: "Gettr".into(),
        webpage_url: format!("https://gettr.com/post/{id}"),
        description: text,
        uploader,
        uploader_id: jstr(user, &["_id"]).or_else(|| jstr(user, &["username"])).or(Some(uid).filter(|u| !u.is_empty())),
        thumbnail: jstr(d, &["main"]).map(|m| url_join(MEDIA, &m)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(d, &["vid_dur"]),
        formats,
        ..Default::default()
    })
}

fn stream_media(r: &Value, id: &str) -> Result<Media> {
    let b = &r["broadcast"];
    let live = jstr(b, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("GETTR: this stream has no video"))?;
    let ts = jnum(b, &["startAt"]).map(|ms| (ms / 1000.0) as i64);
    Ok(Media {
        id: id.to_string(),
        title: jstr(r, &["postData", "ttl"]).unwrap_or_else(|| id.to_string()),
        extractor: "GettrStreaming".into(),
        webpage_url: format!("https://gettr.com/streaming/{id}"),
        description: jstr(r, &["postData", "dsc"]),
        thumbnails: r["postData"]["imgs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|i| Thumbnail { url: url_join(MEDIA, i), ..Default::default() })
            .collect(),
        uploader: jstr(r, &["liveHostInfo", "nickname"]),
        uploader_id: jstr(r, &["liveHostInfo", "_id"]),
        view_count: ju64(b, &["viewsCount"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(b, &["duration"]).map(|ms| ms / 1000.0),
        is_live: b["isLive"].as_bool(),
        formats: vec![Format::hls("hls", &live)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Post(id) => {
            let api = http.get_json(&format!("https://api.gettr.com/u/post/{id}?incl=%22poststats%7Cuserinfo%22"), &[]).await?;
            let api = result(api, "this post")?;
            let d = &api["data"];
            if d["nfound"].as_bool() == Some(true) {
                return Err(ExtractError::unavailable("GETTR: no such post (removed?)"));
            }
            if d["p_type"].as_str() == Some("stream") {
                return Ok(Extracted::Url { url: format!("https://gettr.com/streaming/{id}") });
            }
            if d["vid"].is_null() && d["ovid"].is_null() {
                if let Some(u) = jstr(d, &["prevsrc"]).filter(|u| u.starts_with("http")) {
                    return Ok(Extracted::Url { url: u });
                }
                if let Some(s) = jstr(&api, &["aux", "shrdpst", "_id"]).or_else(|| jstr(d, &["rpstIds", "0"])) {
                    return Ok(Extracted::Url { url: format!("https://gettr.com/post/{s}") });
                }
                return Err(ExtractError::unavailable("GETTR: there's no video in this post"));
            }
            // The page's description only matters when the post has no text of its own.
            let page_desc = if jstr(d, &["txt"]).is_none() {
                match http.get_text(url, &[]).await {
                    Ok((_, page)) => meta(&page, &["og:description", "description"]),
                    Err(_) => None,
                }
            } else {
                None
            };
            Ok(Extracted::Video(post_media(&api, &id, page_desc).ok_or_else(|| ExtractError::unavailable("GETTR: no video"))?))
        }
        Kind::Stream(id) => {
            let r = http.post_json(&format!("https://api.gettr.com/u/live/join/{id}"), &json!({}), &[]).await?;
            let r = result(r, "this stream")?;
            Ok(Extracted::Video(stream_media(&r, &id)?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.gettr.com/post/pcf6uv838f"), Some(Kind::Post("pcf6uv838f".into())));
        assert_eq!(kind("https://gettr.com/post/p4iahp"), Some(Kind::Post("p4iahp".into())));
        assert_eq!(kind("https://gettr.com/streaming/psoiulc122"), Some(Kind::Stream("psoiulc122".into())));
        assert_eq!(kind("https://gettr.com/user/epochtv"), None);
    }

    #[test]
    fn parse() {
        let api = json!({"data": {"_id": "pcf6uv838f", "uid": "epochtv", "txt": "Hello\n\nmore","cdate": 1632782451058u64, "vid_dur": "58.5585",
            "vid": "group21/a/out.m3u8", "ovid": "group21/a/b.mp4", "vid_wid": "854", "vid_hgt": "480"},
            "aux": {"uinf": {"epochtv": {"nickname": "EpochTV", "username": "epochtv"}}}});
        let m = post_media(&api, "pcf6uv838f", None).unwrap();
        assert_eq!(m.title, "EpochTV - Hello");
        assert_eq!(m.formats[0].url, "https://media.gettr.com/group21/a/out.m3u8");
        assert_eq!(m.formats[1].height, Some(480));
        assert_eq!(m.upload_date.as_deref(), Some("20210927"));
        assert_eq!(m.duration, Some(58.5585));
        let r = json!({"broadcast": {"url": "https://stream.live.gettr.com/m/s.m3u8", "isLive": false, "startAt": 1644080997164u64, "duration": 5180184},
            "postData": {"ttl": "Day 1", "imgs": ["g/x.png"]}, "liveHostInfo": {"nickname": "C", "_id": "cc"}});
        let s = stream_media(&r, "psoiulc122").unwrap();
        assert_eq!(s.title, "Day 1");
        assert_eq!(s.duration, Some(5180.184));
        assert_eq!(s.upload_date.as_deref(), Some("20220205"));
    }
}
