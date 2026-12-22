//! Pinterest video pins (`pinterest.<tld>/pin/<id>/`, `pin.it/<code>`) through the web app's pin resource: the MP4
//! and HLS renditions of a video pin or an idea (story) pin's video. A pin of an outside video is handed on. A board
//! (`pinterest.<tld>/<user>/<board>/`) is a playlist of its video pins, read from the board feed as yt-dlp's
//! PinterestCollection does.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    host(url) == "pin.it" && path_parts(url).len() == 1 || pin_id(url).is_some() || board(url).is_some()
}

fn pinterest_host(url: &str) -> bool {
    let h = host(url);
    let base = h.split('.').skip_while(|p| *p != "pinterest").collect::<Vec<_>>();
    base.first() == Some(&"pinterest") && base.len() >= 2
}

/// A board (`pinterest.<tld>/<user>/<board>/`): (user, board slug).
fn board(url: &str) -> Option<(String, String)> {
    if !pinterest_host(url) || pin_id(url).is_some() {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [user, slug] | [user, slug, _] => {
            const NOT_USERS: [&str; 12] = ["pin", "ideas", "search", "today", "settings", "business", "_", "resource", "explore", "categories", "topics", "videos"];
            let ok = |s: &str| !s.is_empty() && !s.starts_with('_');
            const NOT_BOARDS: [&str; 5] = ["boards", "pins", "followers", "following", "more_ideas"];
            (ok(user) && ok(slug) && !NOT_USERS.contains(&user.as_str()) && !NOT_BOARDS.contains(&slug.as_str()) && p.len() == 2)
                .then(|| (user.clone(), slug.clone()))
        }
        _ => None,
    }
}

async fn resource(http: &Http, name: &str, options: &Value) -> Result<Value> {
    let data = serde_json::json!({ "options": options }).to_string();
    let d = http
        .get_json(
            &format!("https://www.pinterest.com/resource/{name}Resource/get/?data={}", enc(&data)),
            &[("X-Pinterest-PWS-Handler", "www/[username].js"), ("Accept", "application/json")],
        )
        .await?;
    Ok(d["resource_response"].clone())
}

/// Whether a pin item has a video of its own (a video pin or an idea pin with a video page).
fn has_video(pin: &Value) -> bool {
    pin["videos"]["video_list"].is_object()
        || pin.pointer("/story_pin_data/pages").and_then(Value::as_array).into_iter().flatten().any(|p| {
            p["blocks"].as_array().into_iter().flatten().any(|b| b["video"]["video_list"].is_object())
        })
}

/// A board's feed pins can't be opened by their own link (their ids are the feed's), so a playlist entry is the board's
/// link with `#dx-pin=<id>`, read back from the feed.
const PIN: &str = "#dx-pin=";

async fn extract_board(http: &Http, url: &str, user: &str, slug: &str) -> Result<Extracted> {
    let want = url.split_once(PIN).map(|(_, p)| p.to_string()).filter(|p| !p.is_empty());
    let base = url.split('#').next().unwrap_or(url).to_string();
    let b = resource(http, "Board", &serde_json::json!({"slug": slug, "username": user})).await.map_err(|e| {
        if e.code == "NOT_FOUND" { ExtractError::new("NOT_FOUND", format!("Pinterest: no board {user}/{slug}")) } else { e }
    })?;
    let board = &b["data"];
    let id = jstr(board, &["id"]).ok_or_else(|| ExtractError::new("NOT_FOUND", format!("Pinterest: no board {user}/{slug}")))?;
    let mut entries: Vec<crate::extract::Entry> = Vec::new();
    let mut bookmark: Option<String> = None;
    for _ in 0..100 {
        let mut opts = serde_json::json!({"board_id": id, "page_size": 250});
        if let Some(bm) = &bookmark {
            opts["bookmarks"] = serde_json::json!([bm]);
        }
        let feed = resource(http, "BoardFeed", &opts).await?;
        for item in feed["data"].as_array().into_iter().flatten() {
            if jstr(item, &["type"]).as_deref() != Some("pin") || !has_video(item) {
                continue;
            }
            let Some(pid) = jstr(item, &["id"]) else { continue };
            if want.as_deref() == Some(pid.as_str()) {
                return pin_extracted(item, &pid, &format!("{base}{PIN}{pid}"));
            }
            if entries.iter().any(|e| e.id.as_deref() == Some(pid.as_str())) {
                continue;
            }
            let title = jstr(item, &["title"]).filter(|t| !t.trim().is_empty()).or_else(|| jstr(item, &["grid_title"]).filter(|t| !t.trim().is_empty()));
            entries.push(crate::extract::Entry {
                url: format!("{base}{PIN}{pid}"),
                id: Some(pid),
                title,
                duration: item["videos"]["video_list"].as_object().and_then(|m| m.values().find_map(|v| jnum(v, &["duration"]))).map(|ms| ms / 1000.0),
                uploader: jstr(item, &["pinner", "full_name"]),
            });
        }
        bookmark = jstr(&feed, &["bookmark"]).filter(|b| !b.is_empty() && b != "-end-");
        if bookmark.is_none() {
            break;
        }
    }
    if let Some(p) = want {
        return Err(ExtractError::unavailable(format!("Pinterest: pin {p} is no longer on this board")));
    }
    Ok(Extracted::Playlist(crate::extract::Playlist {
        id,
        title: jstr(board, &["name"]).unwrap_or_else(|| slug.to_string()),
        extractor: "pinterest:collection".into(),
        webpage_url: base,
        uploader: jstr(board, &["owner", "full_name"]).or_else(|| Some(user.to_string())),
        entries,
    }))
}

fn pin_id(url: &str) -> Option<String> {
    if !pinterest_host(url) {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "pin")?;
    let id = p.get(i + 1)?.rsplit("--").next()?.to_string();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then_some(id)
}

fn formats_from(list: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for (key, v) in list.as_object().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let mut f = if key.contains("HLS") || u.contains(".m3u8") { Format::hls(&key.to_ascii_lowercase(), &u) } else { Format::http(&key.to_ascii_lowercase(), &u, "mp4") };
        if f.protocol == crate::extract::Protocol::Https {
            f.width = ju64(v, &["width"]).map(|x| x as u32);
            f.height = ju64(v, &["height"]).map(|x| x as u32);
        }
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((user, slug)) = board(url) {
        return extract_board(http, url, &user, &slug).await;
    }
    let url = if host(url) == "pin.it" { http.probe(url, &[]).await?.0 } else { url.to_string() };
    let id = pin_id(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let data = format!(r#"{{"options":{{"field_set_key":"unauth_react_main_pin","id":"{id}"}}}}"#);
    let d = http
        .get_json(
            &format!("https://www.pinterest.com/resource/PinResource/get/?data={}", enc(&data)),
            &[("X-Pinterest-PWS-Handler", "www/[username].js"), ("Accept", "application/json")],
        )
        .await?;
    let pin = d.pointer("/resource_response/data").filter(|p| p.is_object()).ok_or_else(|| ExtractError::unavailable("Pinterest: pin not found"))?;
    pin_extracted(pin, &id, &format!("https://www.pinterest.com/pin/{id}/"))
}

/// A pin's video (from the pin resource, or a board feed's item).
fn pin_extracted(pin: &Value, id: &str, page: &str) -> Result<Extracted> {
    let mut formats = formats_from(&pin["videos"]["video_list"]);
    let mut duration = pin["videos"]["video_list"].as_object().and_then(|m| m.values().find_map(|v| jnum(v, &["duration"])));
    if formats.is_empty() {
        for page in pin.pointer("/story_pin_data/pages").and_then(Value::as_array).into_iter().flatten() {
            for b in page["blocks"].as_array().into_iter().flatten() {
                if b["video"]["video_list"].is_object() && formats.is_empty() {
                    formats = formats_from(&b["video"]["video_list"]);
                    duration = b["video"]["video_list"].as_object().and_then(|m| m.values().find_map(|v| jnum(v, &["duration"])));
                }
            }
        }
    }
    if formats.is_empty() {
        if let Some(src) = jstr(pin, &["embed", "src"]) {
            return Ok(Extracted::Url { url: src });
        }
        return Err(ExtractError::unavailable("this Pinterest pin has no video"));
    }
    let thumbs: Vec<Thumbnail> = pin["images"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, i)| Some(Thumbnail { url: jstr(i, &["url"])?, width: ju64(i, &["width"]).map(|x| x as u32), height: ju64(i, &["height"]).map(|x| x as u32) }))
        .collect();
    let ts = jstr(pin, &["created_at"]).and_then(|t| parse_rfc2822(&t));
    let title = jstr(pin, &["title"])
        .filter(|t| !t.trim().is_empty())
        .or_else(|| jstr(pin, &["grid_title"]).filter(|t| !t.trim().is_empty()))
        .or_else(|| jstr(pin, &["description"]).and_then(|d| crate::extract::util::title_from_text(&d, 80)))
        .unwrap_or_else(|| format!("Pin {id}"));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title,
        extractor: "pinterest".into(),
        webpage_url: page.to_string(),
        description: jstr(pin, &["description"]).filter(|d| !d.trim().is_empty()),
        uploader: jstr(pin, &["closeup_attribution", "full_name"]).or_else(|| jstr(pin, &["pinner", "full_name"])),
        uploader_id: jstr(pin, &["closeup_attribution", "id"]).or_else(|| jstr(pin, &["pinner", "id"])),
        duration: duration.map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: ju64(pin, &["reaction_counts", "1"]),
        thumbnail: thumbs.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    }))
}

/// Seconds since 1970 of `Thu, 25 Jun 2020 08:27:02 +0000`.
fn parse_rfc2822(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split_whitespace().collect();
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|x| Some(x) == p.get(2))? + 1;
    let tz = p.get(5).map(|z| format!("{}:{}", &z[..3], &z[3..])).unwrap_or_else(|| "Z".into());
    crate::extract::util::unix_from_iso(&format!("{}-{m:02}-{:02}T{}{}", p.get(3)?, p.get(1)?.parse::<u32>().ok()?, p.get(4)?, tz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_and_dates() {
        assert_eq!(pin_id("https://www.pinterest.com/pin/664281013778109217/").as_deref(), Some("664281013778109217"));
        assert_eq!(pin_id("https://in.pinterest.com/pin/some-title--1084663891475263837/").as_deref(), Some("1084663891475263837"));
        assert_eq!(pin_id("https://www.pinterest.co.uk/pin/664281013778109217").as_deref(), Some("664281013778109217"));
        assert_eq!(pin_id("https://www.pinterest.com/someone/boards/"), None);
        assert!(matches("https://pin.it/3MvKZdl"));
        assert_eq!(board("https://www.pinterest.ca/mashal0407/cool-diys/"), Some(("mashal0407".into(), "cool-diys".into())));
        assert_eq!(board("https://www.pinterest.ca/fudohub/videos/"), Some(("fudohub".into(), "videos".into())));
        assert_eq!(board("https://www.pinterest.com/pin/664281013778109217/"), None);
        assert_eq!(board("https://www.pinterest.com/ideas/cats/123/"), None);
        assert_eq!(board("https://www.pinterest.com/someone/"), None);
        assert!(has_video(&serde_json::json!({"story_pin_data": {"pages": [{"blocks": [{"video": {"video_list": {}}}]}]}})));
        assert_eq!(parse_rfc2822("Thu, 25 Jun 2020 08:27:02 +0000"), Some(1593073622));
        let l = serde_json::json!({"V_720P":{"url":"https://v/720p/a.mp4","width":1080,"height":1920},"V_HLSV4":{"url":"https://v/hls/a.m3u8"},"V_HLSV3_MOBILE":{"url":"https://v/hls/a.m3u8"}});
        assert_eq!(formats_from(&l).len(), 2);
    }
}
