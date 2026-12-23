//! StreetVoice (`[tw.]streetvoice.com/<user>/songs/<id>`): song metadata from the v4 API; its HLS, file and original
//! links each come from a POST to `.../song/<id>/<kind>/` (the file and original ones only for signed-in members,
//! `--cookies`).

use super::common::{audio_codec, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn song_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:.+?\.)?streetvoice\.com/[^/]+/songs/([0-9]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    song_id(url).is_some()
}

fn format_for(kind: &str, url: &str) -> Format {
    static ABR: OnceLock<regex::Regex> = OnceLock::new();
    let mut f = if kind == "hls" { Format::hls(kind, url) } else { Format::http(kind, url, "mp3") };
    f.ext = "mp3".into();
    f = f.audio_only(audio_codec("mp3"));
    if let Some(c) = re(&ABR, r"\.mp3\.(\d+)k").captures(url) {
        f.abr = c[1].parse().ok();
        f.tbr = f.abr;
    }
    f
}

fn media_from(song: &Value, id: &str, url: &str, formats: Vec<Format>) -> Result<Media> {
    let title = jstr(song, &["name"]).ok_or_else(|| ExtractError::unavailable("StreetVoice: no such song"))?;
    let ts = jstr(song, &["created_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "StreetVoice".into(),
        webpage_url: url.to_string(),
        description: jstr(song, &["synopsis"]).map(|s| s.trim().to_string()),
        duration: jnum(song, &["length"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(song, &["user", "profile", "nickname"]),
        uploader_id: jstr(song, &["user", "id"]),
        view_count: jnum(song, &["plays_count"]).map(|n| n as u64),
        like_count: jnum(song, &["likes_count"]).map(|n| n as u64),
        thumbnail: jstr(song, &["image"]),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = song_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let base = format!("https://streetvoice.com/api/v4/song/{id}/");
    let song = http
        .get_json(&format!("{base}?fields=album,comments_count,created_at,id,image,length,likes_count,name,nickname,plays_count,profile,share_count,synopsis,user,username"), &[])
        .await?;
    let mut formats = Vec::new();
    for (suffix, kind) in [("hls/file", "hls"), ("file", "http"), ("file/original", "original")] {
        let Ok(v) = http.post_empty(&format!("{base}{suffix}/"), &[("Referer", url)]).await else { continue };
        if let Some(u) = jstr(&v, &["file"]) {
            formats.push(format_for(kind, &u));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::login("StreetVoice: no playable file for this song (sign in with --cookies)"));
    }
    Ok(Extracted::Video(media_from(&song, &id, url, formats)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_song() {
        assert_eq!(song_id("https://streetvoice.com/skippylu/songs/123688/").as_deref(), Some("123688"));
        assert_eq!(song_id("http://tw.streetvoice.com/skippylu/songs/94440/").as_deref(), Some("94440"));
        assert!(!matches("https://streetvoice.com/skippylu/"));
        let f = format_for("hls", "https://akhls.streetvoice.com/music/x.mp3.192khls.mp3.m3u8");
        assert_eq!(f.abr, Some(192.0));
        assert_eq!(f.vcodec.as_deref(), Some("none"));
        let s = json!({"name": "流浪", "length": 270, "created_at": "2010-09-23T17:07:41", "user": {"id": 627810, "profile": {"nickname": "Crispy脆樂團"}}});
        let m = media_from(&s, "123688", "u", vec![f]).unwrap();
        assert_eq!(m.uploader_id.as_deref(), Some("627810"));
        assert_eq!(m.upload_date.as_deref(), Some("20100923"));
    }
}
