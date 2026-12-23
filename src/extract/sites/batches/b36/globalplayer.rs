//! Global Player, UK radio (Heart, Capital, LBC, Classic FM, Smooth, ...). yt-dlp's classes:
//! - GlobalPlayerLive (`globalplayer.com/live/<station>/<region>/`): the station's free Icecast stream;
//! - GlobalPlayerLivePlaylist (`/playlists/<id>/`): a live themed stream;
//! - GlobalPlayerAudio (`/podcasts/<id>/`, `/catchup/<station>/<region>/<show>/`): a podcast's or show's episodes;
//! - GlobalPlayerAudioEpisode (`/podcasts/episodes/<id>/`, `/catchup/<station>/<region>/episodes/<id>/`);
//! - GlobalPlayerVideo (`/videos/<id>/`).
//! Pages are Next.js; the `playables` API answers each item's playback links, of which dx takes the first one any
//! listener may use (`canUse: "true"`). Live streams announce their bitrate and sample rate in Icecast headers,
//! which become the format's `abr`/`asr`.

use super::common::{audio_codec, icy_info, next_data, re};
use crate::extract::util::{jstr, parse_duration, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const PLAYABLES: &str = "https://bff-web-guacamole.musicradio.com/playables";

#[derive(Debug, PartialEq)]
enum Page {
    Live(String),
    LivePlaylist(String),
    /// (id, path prefix up to the id, is a podcast)
    Audio(String, String, bool),
    Episode(String, bool),
    Video(String),
}

fn page(url: &str) -> Option<Page> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static AUDIO: OnceLock<regex::Regex> = OnceLock::new();
    static LIVE: OnceLock<regex::Regex> = OnceLock::new();
    static LPL: OnceLock<regex::Regex> = OnceLock::new();
    static VIDEO: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EP, r"^https?://www\.globalplayer\.com/(?:(podcasts)|catchup/\w+/\w+)/episodes/(\w+)/?(?:$|[?#])").captures(url) {
        return Some(Page::Episode(c[2].to_string(), c.get(1).is_some()));
    }
    if let Some(c) = re(&AUDIO, r"^https?://www\.globalplayer\.com/((podcasts)/|catchup/\w+/\w+/)(\w+)/?(?:$|[?#])").captures(url) {
        return Some(Page::Audio(c[3].to_string(), c[1].to_string(), c.get(2).is_some()));
    }
    if let Some(c) = re(&LIVE, r"^https?://www\.globalplayer\.com/live/(\w+)/\w+").captures(url) {
        return Some(Page::Live(c[1].to_string()));
    }
    if let Some(c) = re(&LPL, r"^https?://www\.globalplayer\.com/playlists/(\w+)").captures(url) {
        return Some(Page::LivePlaylist(c[1].to_string()));
    }
    let c = re(&VIDEO, r"^https?://www\.globalplayer\.com/videos/(\w+)").captures(url)?;
    Some(Page::Video(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

async fn page_props(http: &Http, url: &str) -> Result<Value> {
    let (_, html) = http.get_text(url, &[]).await?;
    next_data(&html)
        .map(|d| d["props"]["pageProps"].clone())
        .ok_or_else(|| ExtractError::parse("Global Player: no page data"))
}

/// The first playback link anyone may use.
fn playback_url(data: &Value) -> Option<String> {
    data["playback"]
        .as_array()?
        .iter()
        .filter(|p| p["canUse"].as_str() == Some("true"))
        .find_map(|p| jstr(p, &["url"]).filter(|u| u.starts_with("http")))
}

/// An audio-only format for a playback link: HLS for `.m3u8`, else the file or stream itself.
fn audio_format(u: &str, live_ext: Option<&str>) -> Format {
    let ext = url_ext(u);
    if ext.as_deref() == Some("m3u8") {
        let mut f = Format::hls("hls", u);
        f.vcodec = Some("none".into());
        f.ext = "m4a".into();
        return f;
    }
    let ext = ext.filter(|e| audio_codec(e).is_some()).or(live_ext.map(str::to_string)).unwrap_or_else(|| "mp3".into());
    Format::http(&ext, u, &ext).audio_only(audio_codec(&ext).unwrap_or(&ext))
}

/// A live Icecast format with what the stream's headers say about it.
async fn live_format(http: &Http, u: &str) -> Format {
    let mut f = audio_format(u, Some("aac"));
    if f.protocol == crate::extract::Protocol::Https {
        let (ct, abr, asr) = icy_info(http, u).await;
        if let Some(c) = ct.as_deref().and_then(audio_codec) {
            f.acodec = Some(c.into());
            f.ext = if c == "mp3" { "mp3".into() } else { "aac".into() };
            f.format_id = f.ext.clone();
        }
        f.abr = abr;
        f.tbr = abr;
        f.asr = asr;
    }
    f
}

fn meta_text(m: &Value, key: &str) -> Option<String> {
    jstr(m, &[key]).map(|s| super::common::clean_html(&s)).filter(|s| !s.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Live(slug) => {
            let props = page_props(http, url).await?;
            let st = &props["station"];
            let id = jstr(st, &["id"]).ok_or_else(|| ExtractError::parse("Global Player: no station id"))?;
            let data = http.get_json(&format!("{PLAYABLES}/{id}"), &[]).await?;
            let u = playback_url(&data).ok_or_else(|| ExtractError::unavailable("Global Player: no free stream for this station"))?;
            Ok(Extracted::Video(Media {
                title: jstr(st, &["name"]).unwrap_or(slug),
                id,
                extractor: "GlobalPlayerLive".into(),
                webpage_url: url.to_string(),
                description: jstr(st, &["tagline"]),
                is_live: Some(true),
                formats: vec![live_format(http, &u).await],
                ..Default::default()
            }))
        }
        Page::LivePlaylist(id) => {
            let props = page_props(http, url).await?;
            let m = &props["playlistData"];
            let u = jstr(m, &["streamUrl"]).ok_or_else(|| ExtractError::unavailable("Global Player: this playlist has no stream"))?;
            Ok(Extracted::Video(Media {
                title: jstr(m, &["title"]).unwrap_or_else(|| id.clone()),
                id,
                extractor: "GlobalPlayerLivePlaylist".into(),
                webpage_url: url.to_string(),
                description: meta_text(m, "description"),
                is_live: Some(true),
                formats: vec![live_format(http, &u).await],
                ..Default::default()
            }))
        }
        Page::Audio(id, path, podcast) => {
            let props = page_props(http, url).await?;
            let info = if podcast {
                &props["podcastInfo"]
            } else if props.get("catchupShow").is_some() {
                &props["catchupShow"]
            } else {
                &props["catchupInfo"]
            };
            let m = &info["metadata"];
            let entries = info["blocks"][1]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| {
                    let eid = jstr(b, &["id"])?;
                    Some(Entry {
                        url: format!("https://www.globalplayer.com/{path}episodes/{eid}/"),
                        id: Some(eid),
                        title: jstr(b, &["title"]),
                        duration: jstr(b, &["duration"]).and_then(|d| parse_duration(&d)),
                        uploader: None,
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                title: jstr(m, &["title"]).unwrap_or_else(|| id.clone()),
                id,
                extractor: "GlobalPlayerAudio".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
        Page::Episode(id, podcast) => {
            let props = page_props(http, url).await?;
            let m = if podcast { &props["podcastEpisode"]["metadata"] } else { &props["catchupEpisode"]["metadata"] };
            let data = http.get_json(&format!("{PLAYABLES}/{id}"), &[]).await?;
            let u = playback_url(&data).ok_or_else(|| ExtractError::unavailable("Global Player: no free playback for this episode"))?;
            Ok(Extracted::Video(Media {
                title: jstr(m, &["title"]).or_else(|| jstr(&data, &["title"])).unwrap_or_else(|| id.clone()),
                id,
                extractor: "GlobalPlayerAudioEpisode".into(),
                webpage_url: url.to_string(),
                description: meta_text(m, "description"),
                uploader: jstr(m, &["author"]).or_else(|| jstr(&data, &["showTitle"])),
                duration: jstr(&data, &["duration"]).and_then(|d| parse_duration(&d)),
                thumbnail: jstr(&data, &["image", "url"]),
                formats: vec![audio_format(&u, None)],
                ..Default::default()
            }))
        }
        Page::Video(id) => {
            let props = page_props(http, url).await?;
            let m = &props["videoData"];
            let u = jstr(m, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Global Player: no video"))?;
            let f = if url_ext(&u).as_deref() == Some("m3u8") { Format::hls("hls", &u) } else { Format::http("http", &u, "mp4") };
            Ok(Extracted::Video(Media {
                title: jstr(m, &["title"]).unwrap_or_else(|| id.clone()),
                id,
                extractor: "GlobalPlayerVideo".into(),
                webpage_url: url.to_string(),
                description: meta_text(m, "description"),
                formats: vec![f],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(page("https://www.globalplayer.com/live/smoothchill/uk/"), Some(Page::Live("smoothchill".into())));
        assert_eq!(page("https://www.globalplayer.com/playlists/8bLk/"), Some(Page::LivePlaylist("8bLk".into())));
        assert_eq!(page("https://www.globalplayer.com/podcasts/42KuaM/"), Some(Page::Audio("42KuaM".into(), "podcasts/".into(), true)));
        assert_eq!(
            page("https://www.globalplayer.com/catchup/lbc/uk/46vyD7z/"),
            Some(Page::Audio("46vyD7z".into(), "catchup/lbc/uk/".into(), false))
        );
        assert_eq!(page("https://www.globalplayer.com/podcasts/episodes/7DrorSc/"), Some(Page::Episode("7DrorSc".into(), true)));
        assert_eq!(
            page("https://www.globalplayer.com/catchup/lbc/uk/episodes/2zGmrV6DnvogKkNCXkwkQ8HQTA/"),
            Some(Page::Episode("2zGmrV6DnvogKkNCXkwkQ8HQTA".into(), false))
        );
        assert_eq!(page("https://www.globalplayer.com/videos/2JsSZ7Gm2uP/"), Some(Page::Video("2JsSZ7Gm2uP".into())));
        assert!(page("https://www.globalplayer.com/").is_none());
    }

    #[test]
    fn playback() {
        let d = serde_json::json!({"playback":[{"url":"https://hls.thisisdax.com/x/master.m3u8","canUse":"(bun.heart) & cap.license"},
            {"url":"https://media-ssl.musicradio.com/HeartUK","canUse":"true"}]});
        assert_eq!(playback_url(&d).as_deref(), Some("https://media-ssl.musicradio.com/HeartUK"));
        let f = audio_format("https://dax.captivate.fm/x/TRAILER.mp3?aw=1", None);
        assert_eq!((f.ext.as_str(), f.acodec.as_deref(), f.vcodec.as_deref()), ("mp3", Some("mp3"), Some("none")));
        let f = audio_format("https://media-ssl.musicradio.com/HeartUK", Some("aac"));
        assert_eq!((f.ext.as_str(), f.acodec.as_deref()), ("aac", Some("aac")));
    }
}
