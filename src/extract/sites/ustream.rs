//! IBM Video Streaming, formerly Ustream: public recorded videos (`video.ibm.com/recorded/<id>`,
//! `video.ibm.com/embed/recorded/<id>`, the old `ustream.tv` links). Metadata comes from `api.ustream.tv`; the stream
//! from the player's long-polling media service (UMS), which answers with the recording's HLS playlist. Channel
//! embeds (`/embed/<channel id>`) list the channel's off-air recordings, channel pages (`/channel/<slug>`) the
//! channel's recordings from the public API. Live channels are not recorded.

use crate::extract::util::{enc, host, jnum, jstr, path_parts, unsmuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    parse_ref(url).is_some()
}

enum Ref {
    Recorded(String),
    Channel(String),
    /// A channel page (`ustream.tv/channel/<slug>`, `video.ibm.com/channel/<slug>`).
    ChannelPage(String),
}

fn parse_ref(url: &str) -> Option<Ref> {
    let h = host(url);
    if !matches!(h.as_str(), "video.ibm.com" | "ustream.tv") {
        return None;
    }
    let p = path_parts(url);
    let digits = |s: Option<&String>| s.filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())).cloned();
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["recorded", ..] => digits(p.get(1)).map(Ref::Recorded),
        ["embed", "recorded", ..] => digits(p.get(2)).map(Ref::Recorded),
        ["embed", ..] => digits(p.get(1)).map(Ref::Channel),
        ["channel", slug, ..] => Some(Ref::ChannelPage(slug.to_string())),
        _ => None,
    }
}

/// A channel page's recordings: the channel id from its `ustream:channel_id` meta tag, then the public API's video
/// list, page by page (yt-dlp's `socialstream` listing is gone).
async fn channel_page(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let cid = crate::extract::util::meta(&html, &["ustream:channel_id"]).ok_or_else(|| ExtractError::unavailable("IBM Video: no channel on this page"))?;
    let title = http
        .get_json(&format!("https://api.ustream.tv/channels/{cid}.json"), &[])
        .await
        .ok()
        .and_then(|c| jstr(&c, &["channel", "title"]))
        .unwrap_or_else(|| slug.to_string());
    let mut entries: Vec<Entry> = Vec::new();
    for page in 1..=100 {
        let d = http.get_json(&format!("https://api.ustream.tv/channels/{cid}/videos.json?page={page}"), &[]).await?;
        let before = entries.len();
        for v in d["videos"].as_array().into_iter().flatten() {
            let Some(id) = jstr(v, &["id"]).or_else(|| v["id"].as_u64().map(|n| n.to_string())) else { continue };
            if entries.iter().any(|e| e.id.as_deref() == Some(id.as_str())) {
                continue;
            }
            entries.push(Entry {
                url: format!("https://video.ibm.com/recorded/{id}"),
                id: Some(id),
                title: jstr(v, &["title"]),
                duration: jnum(v, &["length"]),
                uploader: None,
            });
        }
        if entries.len() == before || jstr(&d, &["paging", "next"]).is_none() {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist { id: cid, title, extractor: "ustream:channel".into(), webpage_url: page_url, uploader: None, entries }))
}

/// A pseudo-random number below `n` (the UMS connection ids only need to differ between calls).
fn rnd(n: u64) -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let mut x = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x % n
}

/// The first `.m3u8` link anywhere in a UMS answer.
fn find_m3u8(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if s.starts_with("http") && s.contains(".m3u8") => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(find_m3u8),
        Value::Object(o) => o.values().find_map(find_m3u8),
        _ => None,
    }
}

async fn hls_url(http: &Http, id: &str, page: &str) -> Result<Option<String>> {
    for _ in 0..3 {
        let r = rnd(100_000_000);
        let q = format!(
            "type=viewer&appId=11&appVersion=2&rsid={:x}:{:x}&rpin=_rpin.{}&referrer={}&media={id}&application=recorded",
            rnd(100_000_000) + 1,
            rnd(99_999_989) + 7,
            rnd(1_000_000_000_000_000),
            enc(page)
        );
        let first = http.get_json(&format!("https://r{r}-1-{id}-recorded-lp-live.ums.services.video.ibm.com/1/ustream?{q}"), &[]).await?;
        let a = &first[0]["args"][0];
        let cid = a["connectionId"].as_str().map(str::to_string).or_else(|| a["connectionId"].as_u64().map(|n| n.to_string()));
        let (Some(h), Some(cid)) = (jstr(a, &["host"]), cid) else { continue };
        for _ in 0..6 {
            let msgs = http.get_json(&format!("https://{h}/1/ustream?connectionId={}", enc(&cid)), &[]).await?;
            if let Some(u) = find_m3u8(&msgs) {
                return Ok(Some(u));
            }
            if msgs.as_array().is_some_and(|a| a.iter().any(|m| jstr(m, &["cmd"]).as_deref() == Some("reject"))) {
                return Ok(None);
            }
        }
    }
    Ok(None)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = unsmuggle_referer(url);
    match parse_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))? {
        Ref::ChannelPage(slug) => channel_page(http, &url, &slug).await,
        Ref::Channel(cid) => {
            let (_, html) = http.get_text(&url, &[]).await?;
            let ids = crate::extract::util::json_after(&html, "ustream.vars.offAirContentVideoIds=")
                .ok_or_else(|| ExtractError::unavailable("IBM Video: this channel embed lists no recordings (live only?)"))?;
            let entries = ids
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
                .map(|id| Entry { url: format!("https://video.ibm.com/recorded/{id}"), id: Some(id), ..Default::default() })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: cid.clone(),
                title: cid,
                extractor: "ustream:channel".into(),
                webpage_url: url.clone(),
                uploader: None,
                entries,
            }))
        }
        Ref::Recorded(id) => {
            let (status, d) = http.get_json_status(&format!("https://api.ustream.tv/videos/{id}.json"), &[]).await?;
            if let Some(err) = jstr(&d, &["error"]) {
                return Err(if status == 404 || err == "not_found" {
                    ExtractError::unavailable("IBM Video: no such recording (deleted?)")
                } else {
                    ExtractError::unavailable(format!("IBM Video: {err}"))
                });
            }
            let v = &d["video"];
            if jstr(v, &["protect"]).is_some_and(|p| p != "public") {
                return Err(ExtractError::login("IBM Video: this recording is password- or login-protected"));
            }
            let page = format!("https://video.ibm.com/recorded/{id}");
            let mut formats = Vec::new();
            for (k, u) in v["media_urls"].as_object().into_iter().flatten() {
                if let Some(u) = u.as_str().filter(|u| u.starts_with("http")) {
                    let mut f = Format::http(k, u, k);
                    f.filesize = jnum(v, &["file_size"]).map(|s| s as u64);
                    formats.push(f);
                }
            }
            if formats.is_empty() {
                let hls = hls_url(http, &id, &page).await?.ok_or_else(|| ExtractError::unavailable("IBM Video: the media service gave no stream for this recording"))?;
                formats.push(Format::hls("hls", &hls));
            }
            let mut thumbnails: Vec<Thumbnail> = v["thumbnail"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| k.starts_with("image_"))
                .filter_map(|(k, u)| {
                    let (w, h) = k.trim_start_matches("image_").split_once('x')?;
                    Some(Thumbnail { url: u.as_str()?.to_string(), width: w.parse().ok(), height: h.parse().ok() })
                })
                .collect();
            thumbnails.sort_by_key(|t| t.width.unwrap_or(0));
            let ts = jnum(v, &["created_at"]).map(|t| t as i64);
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(v, &["title"]).unwrap_or_else(|| id.clone()),
                extractor: "ustream".into(),
                webpage_url: page,
                description: jstr(v, &["description"]).filter(|s| !s.trim().is_empty()),
                duration: jnum(v, &["length"]),
                timestamp: ts,
                upload_date: ts.map(crate::extract::util::date_from_unix),
                view_count: jnum(v, &["views"]).map(|x| x as u64),
                uploader: jstr(v, &["owner", "username"]),
                uploader_id: jstr(v, &["owner", "id"]),
                thumbnail: thumbnails.last().map(|t| t.url.clone()).or_else(|| jstr(v, &["thumbnail", "default"])),
                thumbnails,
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
    fn refs_and_ums_answers() {
        assert!(matches!(parse_ref("https://video.ibm.com/recorded/129751270"), Some(Ref::Recorded(i)) if i == "129751270"));
        assert!(matches!(parse_ref("https://video.ibm.com/embed/recorded/128240221?&autoplay=true"), Some(Ref::Recorded(i)) if i == "128240221"));
        assert!(matches!(parse_ref("http://www.ustream.tv/recorded/20274954"), Some(Ref::Recorded(_))));
        assert!(matches!(parse_ref("http://www.ustream.tv/embed/10299409"), Some(Ref::Channel(i)) if i == "10299409"));
        assert!(parse_ref("https://video.ibm.com/products").is_none());
        assert!(matches!(parse_ref("http://www.ustream.tv/channel/channeljapan"), Some(Ref::ChannelPage(s)) if s == "channeljapan"));
        assert!(matches!(parse_ref("https://video.ibm.com/channel/6540154"), Some(Ref::ChannelPage(_))));
        let msgs = json!([{"cmd":"moduleInfo","args":[{"stream":[{"name":"uhls","url":"https://x-lp-omega.ums.services.video.ibm.com/playlist/auditorium/recorded/1/playlist.m3u8?token=a"}]}]}]);
        assert!(find_m3u8(&msgs).unwrap().ends_with("playlist.m3u8?token=a"));
        assert!(rnd(10) < 10);
    }
}
