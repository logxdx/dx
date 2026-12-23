//! Hungama (`hungama.com`, `un.hungama.com`): videos, movies, short films and TV episodes (HLS from the site's
//! `get_video_mdn_url` call, metadata from the content API), songs (the audio player data) and albums/playlists
//! (the content API's rows, each a song link). The stream call sits behind Akamai, which answers "Access Denied" to
//! clients outside India (BLOCKED); most of the catalogue also needs a subscription.

use super::common::{get_text_status, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Page {
    Video(String),
    Song(String),
    List(String, String),
}

fn page(url: &str) -> Option<Page> {
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    static SONG: OnceLock<regex::Regex> = OnceLock::new();
    static LIST: OnceLock<regex::Regex> = OnceLock::new();
    const HOST: &str = r"^https?://(?:www\.|un\.)?hungama\.com/";
    if let Some(c) = re(&VIDEO, &format!(r"{HOST}(?:(?:video|movie|short-film)/[^/]+/|tv-show/(?:[^/]+/){{2}}\d+/episode/[^/]+/)(\d+)")).captures(url) {
        return Some(Page::Video(c[1].to_string()));
    }
    if let Some(c) = re(&SONG, &format!(r"{HOST}song/[^/]+/(\d+)")).captures(url) {
        return Some(Page::Song(c[1].to_string()));
    }
    re(&LIST, &format!(r"{HOST}(playlists|album)/[^/]+/(\d+)")).captures(url).map(|c| Page::List(c[1].trim_end_matches('s').to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

async fn content_api(http: &Http, path: &str, id: &str) -> Result<Value> {
    let v = http.get_json(&format!("https://cpage.api.hungama.com/v2/page/content/{id}/{path}/detail?device=web&platform=a&storeId=1"), &[]).await?;
    Ok(v["data"].clone())
}

fn video_media(meta: &Value, id: &str, url: &str, stream: &str, sub: Option<String>) -> Media {
    let d = &meta["head"]["data"];
    let ts = jstr(d, &["releasedate"]).and_then(|s| unix_from_iso(&s.replace('/', "-")));
    let mut m = Media {
        id: id.to_string(),
        title: jstr(d, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Hungama".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["misc", "description"]),
        duration: d["duration"].as_f64(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(d, &["misc", "playcount"]).map(|n| n as u64),
        tags: d["misc"]["keywords"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_string)).collect(),
        thumbnail: jstr(d, &["image"]),
        formats: vec![Format::hls("hls", stream)],
        ..Default::default()
    };
    if let Some(s) = sub {
        m.subtitles.insert("en".into(), vec![Subtitle { url: s, ext: "vtt".into(), name: None }]);
    }
    m
}

async fn video(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let body = http
        .post_form(
            "https://www.hungama.com/index.php?c=common&m=get_video_mdn_url",
            &[("content_id", id)],
            &[("X-Requested-With", "XMLHttpRequest"), ("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")],
        )
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::blocked("hungama.com") } else { e })?;
    if body.contains("<TITLE>Access Denied</TITLE>") {
        return Err(ExtractError::blocked("hungama.com"));
    }
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Hungama: the stream call did not answer JSON"))?;
    let stream = jstr(&v, &["stream_url"]).ok_or_else(|| ExtractError::login("Hungama: no stream for this video (it may need a subscription; pass --cookies)"))?;
    let meta = content_api(http, "movie", id).await.unwrap_or(Value::Null);
    Ok(Extracted::Video(video_media(&meta, id, url, &stream, jstr(&v, &["sub_title"]))))
}

async fn song(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (st, _, body) = get_text_status(http, &format!("https://www.hungama.com/audio-player-data/track/{id}?_country=IN"), &[]).await?;
    let v: Value = serde_json::from_str(&body).map_err(|_| ExtractError::new("EXTRACTOR_FAILED", format!("Hungama: the audio player data call answered {st} without JSON (the site changed its player)")))?;
    let d = &v[0];
    let track = jstr(d, &["song_name"]).ok_or_else(|| ExtractError::unavailable("Hungama: no such song"))?;
    let artist = jstr(d, &["singer_name"]);
    let media_api = jstr(d, &["file"]).or_else(|| jstr(d, &["preview_link"])).ok_or_else(|| ExtractError::login("Hungama: no audio for this song"))?;
    let mj = http.get_json(&media_api, &[]).await?;
    let mut formats = Vec::new();
    if let Some(u) = jstr(&mj, &["response", "media_url"]) {
        let ext = jstr(&mj, &["response", "type"]).unwrap_or_else(|| "mp3".into());
        formats.push(Format::http(&ext, &u, &ext).audio_only(&ext));
    }
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: match &artist {
            Some(a) => format!("{a} - {track}"),
            None => track,
        },
        extractor: "HungamaSong".into(),
        webpage_url: url.to_string(),
        uploader: artist,
        thumbnail: jstr(d, &["img_src"]).or_else(|| jstr(d, &["album_image"])),
        formats,
        ..Default::default()
    }))
}

fn list_entries(data: &Value) -> Vec<Entry> {
    data["body"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let u = jstr(&r["data"], &["misc", "share"]).filter(|u| u.starts_with("http"))?;
            Some(Entry { url: u, id: jstr(&r["data"], &["id"]), title: jstr(&r["data"], &["title"]), ..Default::default() })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Video(id) => video(http, url, &id).await,
        Page::Song(id) => song(http, url, &id).await,
        Page::List(kind, id) => {
            let data = content_api(http, &kind, &id).await?;
            Ok(Extracted::Playlist(Playlist {
                title: jstr(&data, &["head", "data", "title"]).unwrap_or_else(|| id.clone()),
                id,
                extractor: "HungamaAlbumPlaylist".into(),
                webpage_url: url.to_string(),
                entries: list_entries(&data),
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
    fn links() {
        assert_eq!(page("http://www.hungama.com/video/krishna-chants/39349649/"), Some(Page::Video("39349649".into())));
        assert_eq!(page("https://un.hungama.com/short-film/adira/102524179/"), Some(Page::Video("102524179".into())));
        assert_eq!(
            page("https://www.hungama.com/tv-show/padded-ki-pushup/season-1/44139461/episode/ep-02-training-sasu-pathlaag-karing/44139503/"),
            Some(Page::Video("44139503".into()))
        );
        assert_eq!(page("https://www.hungama.com/song/kitni-haseen-zindagi/2931166/"), Some(Page::Song("2931166".into())));
        assert_eq!(page("https://www.hungama.com/album/bhuj-the-pride-of-india/69481490/"), Some(Page::List("album".into(), "69481490".into())));
        assert_eq!(page("https://www.hungama.com/playlists/hindi-jan-to-june-2021/123063/"), Some(Page::List("playlist".into(), "123063".into())));
        assert!(!matches("https://www.hungama.com/"));
    }

    #[test]
    fn answers() {
        let meta = json!({"head": {"data": {"title": "Krishna Chants", "duration": 264, "releasedate": "2018/08/29 00:00:00", "misc": {"playcount": "2", "keywords": ["Devotional"]}}}});
        let m = video_media(&meta, "39349649", "u", "https://x/m.m3u8", None);
        assert_eq!(m.title, "Krishna Chants");
        assert_eq!(m.upload_date.as_deref(), Some("20180829"));
        assert_eq!(m.duration, Some(264.0));
        let d = json!({"body": {"rows": [{"data": {"id": "69481534", "title": "Hanjugam", "misc": {"share": "https://www.hungama.com/song/hanjugam/69481534/"}}}]}});
        assert_eq!(list_entries(&d)[0].url, "https://www.hungama.com/song/hanjugam/69481534/");
    }
}
