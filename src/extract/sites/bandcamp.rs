//! Bandcamp tracks and albums (`<artist>.bandcamp.com/track/<x>`, `/album/<x>`): the page's `data-tralbum` holds the
//! track list and each free-streaming track's 128 kbit/s MP3.

use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, meta, path_parts, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = crate::extract::util::host(url);
    let p = path_parts(url);
    h.ends_with(".bandcamp.com") && matches!(p.first().map(String::as_str), Some("track" | "album")) && p.len() >= 2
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
        assert!(!super::matches("https://x.bandcamp.com/music"));
        let d = serde_json::json!({"a": "09 Jan 2012 00:00:00 GMT"});
        assert_eq!(super::date(&d, "a"), Some(1326067200));
    }
}
