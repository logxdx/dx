//! Bandcamp tracks and albums (`<artist>.bandcamp.com/track/<x>`, `/album/<x>`): the page's `data-tralbum` holds the
//! track list and each free-streaming track's 128 kbit/s MP3. An artist's own page (`<artist>.bandcamp.com`,
//! `/music`) is the playlist of its releases, and a Bandcamp Weekly show (`bandcamp.com/radio?show=<n>`) comes from the
//! radio player's API.

use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, meta, path_parts, query_param, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    release(url) || user(url).is_some() || weekly_show(url).is_some()
}

fn release(url: &str) -> bool {
    let h = crate::extract::util::host(url);
    let p = path_parts(url);
    h.ends_with(".bandcamp.com") && matches!(p.first().map(String::as_str), Some("track" | "album")) && p.len() >= 2
}

/// The artist of an artist page: `<artist>.bandcamp.com` or `<artist>.bandcamp.com/music`.
fn user(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    let name = h.strip_suffix(".bandcamp.com")?;
    if name.is_empty() || name.contains('.') || name == "www" {
        return None;
    }
    let p = path_parts(url);
    (p.is_empty() || p == ["music"]).then(|| name.to_string())
}

/// The show number of `bandcamp.com/radio?show=<n>`.
fn weekly_show(url: &str) -> Option<String> {
    if crate::extract::util::host(url) != "bandcamp.com" || path_parts(url) != ["radio"] {
        return None;
    }
    query_param(url, "show").filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

/// The release links an artist page lists (as yt-dlp's BandcampUserIE reads them), merch left out.
fn user_items(html: &str) -> Vec<String> {
    static LI: OnceLock<Regex> = OnceLock::new();
    static TRACK: OnceLock<Regex> = OnceLock::new();
    static GRID: OnceLock<Regex> = OnceLock::new();
    static ITEMS: OnceLock<Regex> = OnceLock::new();
    let li = LI.get_or_init(|| Regex::new(r#"<li data-item-id=["'][^>]+>\s*<a href=["']([^"']+)"#).unwrap());
    let mut out: Vec<String> = li
        .captures_iter(html)
        .map(|c| c[1].to_string())
        .filter(|h| !h[h.find('/').unwrap_or(h.len())..].starts_with("/merch"))
        .collect();
    if out.is_empty() {
        let tr = TRACK.get_or_init(|| Regex::new(r#"<div[^>]+trackTitle["'][^"']+["']([^"']+)"#).unwrap());
        out = tr.captures_iter(html).map(|c| c[1].to_string()).collect();
    }
    let grid = GRID.get_or_init(|| Regex::new(r#"<[a-z]+[^>]*\bid=["']music-grid["'][^>]*>"#).unwrap());
    let items = ITEMS.get_or_init(|| Regex::new(r#"data-client-items=(?:"([^"]*)"|'([^']*)')"#).unwrap());
    if let Some(c) = grid.find(html).and_then(|t| items.captures(t.as_str())) {
        let raw = c.get(1).or(c.get(2)).map(|m| m.as_str()).unwrap_or("");
        if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(&html_unescape(raw)) {
            out.extend(a.iter().filter_map(|i| jstr(i, &["page_url"])));
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|u| seen.insert(u.clone()));
    out
}

async fn extract_user(http: &Http, url: &str, name: String) -> Result<Extracted> {
    let (final_url, html) = http.get_text(url, &[]).await?;
    let entries: Vec<Entry> =
        user_items(&html).into_iter().map(|h| Entry { url: url_join(&final_url, &h), ..Default::default() }).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable(format!("Bandcamp: {name} lists no releases")));
    }
    Ok(Extracted::Playlist(Playlist {
        id: name.clone(),
        title: format!("Discography of {name}"),
        extractor: "Bandcamp:user".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

async fn extract_weekly(http: &Http, show: String) -> Result<Extracted> {
    let body = serde_json::json!({"item_id": show.parse::<u64>().unwrap_or(0), "item_type": "radio"});
    let d = http.post_json("https://bandcamp.com/api/player/2/player_data_web", &body, &[]).await?;
    let t = &d["tracklist"];
    let stream = jstr(t, &["compiledTrack", "streamUrl"])
        .ok_or_else(|| ExtractError::unavailable(format!("Bandcamp Weekly: show {show} has no stream")))?;
    let fid = query_param(&stream, "enc").unwrap_or_default();
    let (enc, rate) = fid.split_once('-').unwrap_or((fid.as_str(), ""));
    let ext = if enc.is_empty() { "mp3" } else { enc };
    let mut f = Format::http(if fid.is_empty() { "mp3" } else { &fid }, &stream, ext).audio_only(ext);
    f.abr = rate.parse().ok();
    let series = jstr(t, &["subtitle"]);
    let ts = date(t, "date");
    let day = ts.map(date_from_unix).map(|d| format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..]));
    let title = [series, day].into_iter().flatten().collect::<Vec<_>>().join(", ");
    Ok(Extracted::Video(Media {
        id: show.clone(),
        title: if title.is_empty() { jstr(t, &["title"]).unwrap_or_else(|| format!("Bandcamp Weekly {show}")) } else { title },
        extractor: "Bandcamp:weekly".into(),
        webpage_url: format!("https://bandcamp.com/radio?show={show}"),
        description: jstr(t, &["description"]).or_else(|| jstr(t, &["title"])),
        thumbnail: jstr(t, &["imageId"]).map(|i| format!("https://f4.bcbits.com/img/{i}_0.jpg")),
        duration: jnum(t, &["compiledTrack", "duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![f],
        ..Default::default()
    }))
}

fn tralbum(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-tralbum\s*=\s*(?:"([^"]+)"|'([^']+)')"#).unwrap());
    let c = re.captures(html)?;
    let raw = c.get(1).or(c.get(2))?.as_str();
    serde_json::from_str(&html_unescape(raw)).ok()
}

fn date(d: &Value, key: &str) -> Option<i64> {
    // "09 Jan 2012 00:00:00 GMT" style dates, or ISO.
    let s = jstr(d, &[key])?;
    if let Some(t) = unix_from_iso(&s) {
        return Some(t);
    }
    let p: Vec<&str> = s.split_whitespace().collect();
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|x| Some(x) == p.get(1))? + 1;
    unix_from_iso(&format!("{}-{m:02}-{:02}T{}Z", p.get(2)?, p.first()?.parse::<u32>().ok()?, p.get(3).unwrap_or(&"00:00:00")))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(show) = weekly_show(url) {
        return extract_weekly(http, show).await;
    }
    if let Some(name) = user(url) {
        return extract_user(http, url, name).await;
    }
    let (final_url, html) = http.get_text(url, &[]).await?;
    let d = tralbum(&html).ok_or_else(|| ExtractError::parse("Bandcamp page without track data"))?;
    let artist = jstr(&d, &["artist"]);
    let art = meta(&html, &["og:image"]);
    let tracks: Vec<&Value> = d["trackinfo"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let ts = date(&d, "album_release_date").or_else(|| date(&d["current"], "release_date")).or_else(|| date(&d["current"], "publish_date"));
    let is_album = jstr(&d, &["item_type"]).as_deref() == Some("album") || path_parts(&final_url).first().map(String::as_str) == Some("album");
    if is_album {
        let title = jstr(&d, &["current", "title"]).unwrap_or_else(|| "album".into());
        return Ok(Extracted::Playlist(Playlist {
            id: jstr(&d, &["id"]).or_else(|| jstr(&d, &["current", "id"])).unwrap_or_else(|| title.clone()),
            title,
            extractor: "bandcamp".into(),
            webpage_url: final_url.clone(),
            uploader: artist,
            entries: tracks
                .iter()
                .filter_map(|t| {
                    Some(Entry {
                        url: url_join(&final_url, &jstr(t, &["title_link"])?),
                        id: jstr(t, &["track_id"]).or_else(|| jstr(t, &["id"])),
                        title: jstr(t, &["title"]),
                        duration: jnum(t, &["duration"]),
                        uploader: None,
                    })
                })
                .collect(),
        }));
    }
    let t = tracks.first().copied().ok_or_else(|| ExtractError::parse("Bandcamp track without track info"))?;
    let mut formats = Vec::new();
    for (k, u) in t["file"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str() else { continue };
        // Keys look like "mp3-128", "mp3-v0".
        let (codec, rate) = k.split_once('-').unwrap_or((k.as_str(), ""));
        let ext = if codec.starts_with("mp3") { "mp3" } else { codec };
        let mut f = Format::http(k, u, ext).audio_only(if ext == "mp3" { "mp3" } else { codec });
        f.abr = rate.parse().ok();
        f.tbr = f.abr;
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("this Bandcamp track is not free to stream (buy it to download)"));
    }
    let title = jstr(t, &["title"]).or_else(|| jstr(&d, &["current", "title"])).unwrap_or_else(|| "track".into());
    Ok(Extracted::Video(Media {
        id: jstr(t, &["track_id"]).or_else(|| jstr(t, &["id"])).unwrap_or_else(|| title.clone()),
        title,
        extractor: "bandcamp".into(),
        webpage_url: final_url,
        uploader: artist,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(t, &["duration"]),
        description: jstr(&d, &["current", "about"]),
        thumbnail: art,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links_and_dates() {
        assert!(super::matches("https://benprunty.bandcamp.com/track/lanius-battle"));
        assert!(super::matches("https://x.bandcamp.com/album/y"));
        assert!(super::matches("https://x.bandcamp.com/music"));
        assert!(!super::matches("https://x.bandcamp.com/merch"));
        assert_eq!(super::user("https://adrianvonziegler.bandcamp.com").as_deref(), Some("adrianvonziegler"));
        assert_eq!(super::user("https://steviasphere.bandcamp.com/music/").as_deref(), Some("steviasphere"));
        assert_eq!(super::user("https://bandcamp.com/"), None);
        assert_eq!(super::user("https://www.bandcamp.com/"), None);
        assert_eq!(super::weekly_show("https://bandcamp.com/radio?show=224").as_deref(), Some("224"));
        assert_eq!(super::weekly_show("https://bandcamp.com/radio/?foo=bar&show=224").as_deref(), Some("224"));
        assert_eq!(super::weekly_show("https://bandcamp.com/radio"), None);
        let d = serde_json::json!({"a": "09 Jan 2012 00:00:00 GMT"});
        assert_eq!(super::date(&d, "a"), Some(1326067200));
    }

    #[test]
    fn user_pages() {
        let html = r#"<ol id="music-grid" data-client-items="[{&quot;page_url&quot;:&quot;/album/fable&quot;},{&quot;page_url&quot;:&quot;/album/b&quot;}]">
            <li data-item-id="album-1" class="x">
              <a href="/album/b"></li><li data-item-id="m-2"><a href="/merch/shirt">"#;
        assert_eq!(super::user_items(html), vec!["/album/b".to_string(), "/album/fable".to_string()]);
        let one = r#"<div id="name-section"><div class="trackTitle"><a href="/album/loom">Loom</a>"#;
        assert_eq!(super::user_items(one), vec!["/album/loom".to_string()]);
    }
}
