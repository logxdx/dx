//! Huya videos (`huya.com/video/play/<id>.html`): the public moment API lists an MP4 and an HLS playlist for each
//! quality. Huya live rooms (`huya.com/<room>`) are recognised but not downloaded: their stream links only play with a
//! signature the web player computes on the client, which dx doesn't reproduce, so they answer `BLOCKED`.

use crate::extract::util::{date_from_unix, host, jnum, jstr, parse_duration, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Target {
    Video(String),
    Live(String),
}

const RESERVED: &[&str] = &["video", "g", "l", "e", "cache.php", "myfollow", "search", "download", "user", "s", "z"];

fn target(url: &str) -> Option<Target> {
    if host(url) != "huya.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [v, play, file] if v == "video" && play == "play" => {
            let id = file.strip_suffix(".html")?;
            (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| Target::Video(id.to_string()))
        }
        [room] if !RESERVED.contains(&room.as_str()) && room.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
            Some(Target::Live(room.clone()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn formats_of(info: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for d in info["definitions"].as_array().into_iter().flatten() {
        let name = jstr(d, &["defName"]).unwrap_or_else(|| jstr(d, &["definition"]).unwrap_or_default());
        let w = jnum(d, &["width"]).map(|x| x as u32);
        let h = jnum(d, &["height"]).map(|x| x as u32);
        let q = jnum(d, &["definition"]).unwrap_or(0.0) as i32;
        let dress = |mut f: Format| {
            f.width = w;
            f.height = h;
            f.format_note = Some(name.clone());
            f.preference = Some(q.min(100_000) / 100);
            f
        };
        if let Some(u) = jstr(d, &["url"]).filter(|u| u.starts_with("http")) {
            let mut f = dress(Format::http(&format!("mp4-{name}"), &u.replacen("http://", "https://", 1), "mp4"));
            f.filesize = jnum(d, &["size"]).map(|x| x as u64);
            out.push(f);
        }
        if let Some(u) = jstr(d, &["m3u8"]).filter(|u| u.starts_with("http")) {
            let mut f = dress(Format::hls(&format!("hls-{name}"), &u.replacen("http://", "https://", 1)));
            f.variant_id = Some(crate::http_dl::stream::plan::SINGLE_VARIANT_ID.to_string());
            f.preference = f.preference.map(|p| p - 1);
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Live(room) => Err(ExtractError::new(
            "BLOCKED",
            format!("Huya live room {room}: its stream links need a signature the web player computes on the client, which dx doesn't reproduce"),
        )),
        Target::Video(id) => {
            let d = http.get_json(&format!("https://liveapi.huya.com/moment/getMomentContent?videoId={id}"), &[("Referer", "https://www.huya.com/")]).await?;
            let m = &d["data"]["moment"];
            let v = &m["videoInfo"];
            let formats = formats_of(v);
            if formats.is_empty() {
                let msg = jstr(&d, &["message"]).or_else(|| jstr(&d, &["msg"])).filter(|s| !s.is_empty()).unwrap_or_else(|| "removed or not public".into());
                return Err(ExtractError::unavailable(format!("Huya video {id}: {msg}")));
            }
            let ts = jnum(m, &["cTime"]).map(|t| t as i64).or_else(|| jnum(v, &["videoUploadTime"]).map(|t| t as i64));
            let thumb = jstr(v, &["videoBigCover"]).or_else(|| jstr(v, &["videoCover"])).map(|t| t.split('?').next().unwrap_or(&t).to_string());
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(v, &["videoTitle"]).unwrap_or_else(|| format!("Huya video {id}")),
                extractor: "huya:video".into(),
                webpage_url: format!("https://www.huya.com/video/play/{id}.html"),
                uploader: jstr(v, &["nickName"]),
                uploader_id: jstr(v, &["uid"]),
                description: jstr(m, &["content"]).filter(|s| !s.trim().is_empty()),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                duration: jstr(v, &["videoDuration"]).and_then(|d| parse_duration(&d)),
                view_count: jnum(v, &["videoPlayNum"]).map(|x| x as u64),
                like_count: jnum(m, &["favorCount"]).map(|x| x as u64),
                thumbnail: thumb,
                tags: v["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).filter(|t| !t.is_empty()).collect(),
                formats,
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
    fn targets() {
        assert_eq!(target("https://www.huya.com/video/play/1127005622.html"), Some(Target::Video("1127005622".into())));
        assert_eq!(target("https://www.huya.com/572329"), Some(Target::Live("572329".into())));
        assert_eq!(target("https://www.huya.com/xiaoyugame"), Some(Target::Live("xiaoyugame".into())));
        assert_eq!(target("https://www.huya.com/g/lol"), None);
        assert_eq!(target("https://www.huya.com/video/"), None);
    }

    #[test]
    fn definitions() {
        let v = json!({"definitions": [
            {"size": "12881261", "width": "1888", "height": "1080", "definition": "4000", "defName": "1080P",
             "url": "http://v.huya.com/a_1080.mp4?x=1", "m3u8": "http://v.huya.com/a_1080.m3u8?x=1"},
            {"size": "4604957", "width": "1260", "height": "720", "definition": "1300", "defName": "720P",
             "url": "http://v.huya.com/a_720.mp4?x=1", "m3u8": ""}
        ]});
        let f = formats_of(&v);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].format_id, "mp4-1080P");
        assert_eq!(f[0].url, "https://v.huya.com/a_1080.mp4?x=1");
        assert_eq!(f[0].filesize, Some(12881261));
        assert_eq!(f[0].height, Some(1080));
        assert!(f[0].preference > f[1].preference && f[1].preference > f[2].preference);
    }
}
