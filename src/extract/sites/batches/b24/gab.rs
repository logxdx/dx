//! Gab posts (`gab.com/<user>/posts/<id>`) through its Mastodon-style status API: the post's videos (a list when it
//! has several), or the link it shares, handed on to whichever extractor takes it.

use super::common::{clean_html, get_status};
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, parse_duration, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

fn post_id(url: &str) -> Option<String> {
    if host(url) != "gab.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [_, posts, id, ..] if posts == "posts" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    post_id(url).is_some()
}

fn videos(d: &Value, id: &str) -> Vec<Media> {
    let author = &d["account"];
    let ts = jstr(d, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let mut out = Vec::new();
    for (idx, m) in d["media_attachments"].as_array().into_iter().flatten().enumerate() {
        if !matches!(m["type"].as_str(), Some("video" | "gifv")) {
            continue;
        }
        let meta = &m["meta"];
        let acodec = jstr(meta, &["audio_encode"]).and_then(|a| a.split([' ', '(']).next().map(str::to_string)).filter(|a| !a.is_empty());
        let asr = jstr(meta, &["audio_bitrate"]).and_then(|a| a.split(' ').next()?.parse::<u32>().ok());
        let mut formats = Vec::new();
        for (fid, key, info) in [("original", "url", &meta["original"]), ("playable", "source_mp4", &meta["playable"])] {
            let Some(u) = jstr(m, &[key]).filter(|u| u.starts_with("http")) else { continue };
            let mut f = Format::http(fid, &u, crate::extract::util::url_ext(&u).as_deref().unwrap_or("mp4"));
            f.width = ju64(info, &["width"]).map(|n| n as u32);
            f.height = ju64(info, &["height"]).map(|n| n as u32);
            f.tbr = jnum(info, &["bitrate"]).map(|b| (b / 1000.0).round());
            f.acodec = acodec.clone().map(|a| if a == "none" { a } else { a.to_ascii_lowercase() });
            f.asr = asr;
            f.fps = jnum(meta, &["fps"]);
            formats.push(f);
        }
        if formats.is_empty() {
            continue;
        }
        let name = jstr(author, &["display_name"]).or_else(|| jstr(author, &["username"])).unwrap_or_default();
        out.push(Media {
            id: format!("{id}-{idx}"),
            title: format!("{name} on Gab"),
            extractor: "Gab".into(),
            webpage_url: jstr(d, &["url"]).unwrap_or_default(),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            description: jstr(d, &["content"]).map(|c| clean_html(&c)).filter(|c| !c.is_empty()),
            duration: jnum(meta, &["duration"]).or_else(|| jstr(meta, &["length"]).and_then(|l| parse_duration(&l))),
            like_count: ju64(d, &["favourites_count"]),
            uploader: jstr(author, &["username"]),
            uploader_id: jstr(author, &["id"]),
            thumbnail: jstr(m, &["preview_url"]),
            formats,
            ..Default::default()
        });
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://gab.com/api/v1/statuses/{id}");
    let (status, _, body) = get_status(http, &api, &[("Accept", "application/json")]).await?;
    if status == 403 && (body.contains("Cloudflare") || body.contains("cf-error")) {
        return Err(ExtractError::blocked("gab.com"));
    }
    if matches!(status, 401 | 403) {
        return Err(ExtractError::login("Gab: this post is only shown to signed-in users (try --cookies)"));
    }
    if status == 404 {
        return Err(ExtractError::unavailable("Gab: no such post"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("{api} answered {status}")));
    }
    let d: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("Gab: not JSON ({e})")))?;
    let mut list = videos(&d, &id);
    // One video of a post that has several (`#dx-item=<id>-<n>`, from the list below).
    if let Some(want) = url.split_once("#dx-item=").map(|(_, w)| w.to_string()) {
        list.retain(|m| m.id == want);
        if list.is_empty() {
            return Err(ExtractError::unavailable("Gab: the post no longer has that video"));
        }
    }
    for m in &mut list {
        if m.webpage_url.is_empty() {
            m.webpage_url = url.to_string();
        }
    }
    match list.len() {
        0 => {
            // A post that shares a link (a video on another site): hand it on; a re-post: its original.
            if let Some(u) = jstr(&d, &["card", "url"]).filter(|u| u.starts_with("http")) {
                return Ok(Extracted::Url { url: u });
            }
            if let Some(u) = jstr(&d, &["reblog", "url"]).or_else(|| jstr(&d, &["quote", "url"])).filter(|u| u.starts_with("http") && *u != url) {
                return Ok(Extracted::Url { url: u });
            }
            Err(ExtractError::unavailable("Gab: there's no video in this post"))
        }
        1 => Ok(Extracted::Video(list.remove(0))),
        _ => Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: list[0].title.clone(),
            extractor: "Gab".into(),
            webpage_url: url.to_string(),
            uploader: list[0].uploader.clone(),
            entries: list
                .iter()
                .enumerate()
                .map(|(i, m)| Entry {
                    url: format!("{}#dx-item={}", url.split('#').next().unwrap_or(url), m.id),
                    id: Some(m.id.clone()),
                    title: Some(format!("{} ({})", m.title, i + 1)),
                    duration: m.duration,
                    uploader: m.uploader.clone(),
                })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(post_id("https://gab.com/SomeBitchIKnow/posts/107163961867310434").as_deref(), Some("107163961867310434"));
        assert_eq!(post_id("https://gab.com/TheLonelyProud/posts/107045884469287653").as_deref(), Some("107045884469287653"));
        assert_eq!(post_id("https://gab.com/SomeBitchIKnow"), None);
        assert_eq!(post_id("https://gab.com/a/posts/x1"), None);
    }

    #[test]
    fn parse() {
        let d = serde_json::json!({"created_at": "2021-10-25T20:04:49.000Z", "content": "<p>Hi</p>",
            "account": {"display_name": "L", "username": "SomeBitchIKnow", "id": "946600"},
            "media_attachments": [{"type": "image"}, {"type": "video", "url": "https://media.gab.com/v.mp4", "source_mp4": "https://media.gab.com/p.mp4",
                "meta": {"original": {"width": 1280, "height": 720, "bitrate": 2000000}, "playable": {"height": 480}, "duration": 12.5,
                    "audio_encode": "aac (LC) (mp4a / 0x6134706D)", "audio_bitrate": "44100 Hz"}}]});
        let v = videos(&d, "1");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "1-1");
        assert_eq!(v[0].title, "L on Gab");
        assert_eq!(v[0].formats.len(), 2);
        assert_eq!(v[0].formats[0].tbr, Some(2000.0));
        assert_eq!(v[0].formats[0].acodec.as_deref(), Some("aac"));
        assert_eq!(v[0].formats[0].asr, Some(44100));
        assert_eq!(v[0].upload_date.as_deref(), Some("20211025"));
    }
}
