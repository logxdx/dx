//! Myspace videos (`myspace.com/<artist>/video/<slug>/<id>`), songs (`myspace.com/<artist>/music/song/<slug>-<id>-<n>`)
//! and albums (`myspace.com/<artist>/music/album/<slug>-<id>`), as yt-dlp's MySpaceIE and MySpaceAlbumIE read them: a
//! video's page carries a `context` JSON with its HLS and MP4 links, a song's play button carries its stream links (or a
//! YouTube id), and an album page lists its songs in `music:song` meta tags. The RTMP links Myspace still names are
//! left out.

use super::common::youtube_watch;
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, json_at, meta, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    Song(String),
    Album(String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    // yt-dlp's patterns name `myspace.com` without `www.`.
    let h = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    if h != "myspace.com" && h != "www.myspace.com" {
        return None;
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [_, "video", _, id, ..] if digits(id) => Some(Kind::Video(id.to_string())),
        [_, "music", "song", slug, ..] => {
            // `<slug>-<song id>-<release id>`
            let mut it = slug.rsplitn(3, '-');
            let (_, song, rest) = (it.next().filter(|r| digits(r))?, it.next().filter(|s| digits(s))?, it.next()?);
            (!rest.is_empty()).then(|| Kind::Song(song.to_string()))
        }
        [_, "music", "album", slug, ..] => {
            let (rest, id) = slug.rsplit_once('-')?;
            (digits(id) && !rest.is_empty()).then(|| Kind::Album(id.to_string()))
        }
        _ => None,
    }
}

/// Myspace answers HTML to a plain browser-like request; without an `Accept` header it can hang up.
const HEADERS: [(&str, &str); 1] = [("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")];

fn formats(hls: Option<String>, http: Option<String>, song: bool, w: Option<u32>, h: Option<u32>) -> Vec<Format> {
    let mut out = Vec::new();
    // A video's HLS link answers 403 (Access Denied) when its MP4 exists; the MP4 alone is the video then.
    let hls = hls.filter(|_| song || http.as_deref().is_none_or(|h| !h.starts_with("http")));
    if let Some(u) = hls.filter(|u| u.starts_with("http")) {
        let mut f = Format::hls("hls", &u);
        if song {
            f = f.audio_only("mp4a.40.2");
            f.ext = "m4a".into();
        }
        out.push(f);
    }
    if let Some(u) = http.filter(|u| u.starts_with("http")) {
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| if song { "m4a".into() } else { "mp4".into() });
        let mut f = Format::http("http", &u, &ext);
        f.width = w;
        f.height = h;
        if song {
            f.vcodec = Some("none".into());
        }
        out.push(f);
    }
    out
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"data-{name}=(?:"([^"]*)"|'([^']*)')"#)).ok()?;
    let c = re.captures(tag)?;
    let v = html_unescape(c.get(1).or(c.get(2))?.as_str());
    (!v.is_empty()).then_some(v)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &HEADERS).await?;
    match k {
        Kind::Album(id) => {
            static SONG: OnceLock<Regex> = OnceLock::new();
            let re = SONG.get_or_init(|| Regex::new(r#""music:song" content="(.*?)""#).unwrap());
            let entries: Vec<Entry> =
                re.captures_iter(&html).map(|c| Entry { url: html_unescape(&c[1]), ..Default::default() }).collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable(format!("Myspace: album {id} lists no songs here (it may be limited to some countries)")));
            }
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: meta(&html, &["og:title"]).unwrap_or(id),
                extractor: "MySpace:album".into(),
                webpage_url: final_url,
                uploader: None,
                entries,
            }))
        }
        Kind::Song(id) => {
            // The play button's attributes run to the end of its line (they hold markup with `>` inside).
            let re = Regex::new(&format!(r#"<button.*data-song-id=(["']){id}["'].*"#)).map_err(|e| ExtractError::parse(e.to_string()))?;
            let tag = re.find(&html).map(|m| m.as_str().to_string()).ok_or_else(|| ExtractError::unavailable("Myspace: no playable song on this page"))?;
            let fmts = formats(attr(&tag, "hls-stream-url"), attr(&tag, "http-stream-url"), true, None, None);
            if fmts.is_empty() {
                if let Some(y) = attr(&tag, "youtube-id").and_then(|y| youtube_watch(&y)) {
                    return Ok(Extracted::Url { url: y });
                }
                if attr(&tag, "vevo-id").is_some() {
                    return Err(ExtractError::unavailable("Myspace: this song plays from Vevo, which is gone"));
                }
                return Err(ExtractError::unavailable("Myspace: found the song but no stream for it"));
            }
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: meta(&html, &["og:title"]).or_else(|| attr(&tag, "title")).unwrap_or(id),
                extractor: "MySpace".into(),
                webpage_url: final_url,
                uploader: attr(&tag, "artist-name"),
                uploader_id: attr(&tag, "artist-username"),
                thumbnail: meta(&html, &["og:image"]),
                duration: attr(&tag, "duration").and_then(|d| d.parse().ok()),
                formats: fmts,
                ..Default::default()
            }))
        }
        Kind::Video(id) => {
            // The first `context = ` on the page is script code; the data is the one that is an object.
            let ctx = html
                .match_indices("context = {")
                .find_map(|(i, _)| json_at(&html, i + "context = ".len()).filter(|c| c.get("video").is_some()))
                .ok_or_else(|| ExtractError::parse("Myspace: video page without its context data"))?;
            let v = &ctx["video"];
            let dim = |k: &str| jnum(v, &[k]).map(|x| x as u32).filter(|x| *x > 0);
            let fmts = formats(jstr(v, &["hlsStreamUrl"]), jstr(v, &["mp4StreamUrl"]), false, dim("width"), dim("height"));
            if fmts.is_empty() {
                return Err(ExtractError::unavailable("Myspace: this video has no stream dx can fetch"));
            }
            let ts = jstr(v, &["dateAdded"]).and_then(|d| unix_from_iso(&d));
            Ok(Extracted::Video(Media {
                id: id.clone(),
                title: jstr(v, &["title"]).unwrap_or(id),
                extractor: "MySpace".into(),
                webpage_url: final_url,
                description: jstr(v, &["description"]),
                thumbnail: jstr(v, &["imageUrl"]),
                uploader: jstr(v, &["artistName"]),
                uploader_id: jstr(v, &["artistUsername"]),
                duration: jnum(v, &["duration"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                formats: fmts,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://myspace.com/fiveminutestothestage/video/little-big-town/109594919"), Some(Kind::Video("109594919".into())));
        assert_eq!(kind("https://myspace.com/killsorrow/music/song/of-weakened-soul...-93388656-103880681"), Some(Kind::Song("93388656".into())));
        assert_eq!(kind("https://myspace.com/thelargemouthbassband/music/song/02-pure-eyes.mp3-94422330-105113388"), Some(Kind::Song("94422330".into())));
        assert_eq!(kind("https://myspace.com/killsorrow/music/album/the-demo-18596029"), Some(Kind::Album("18596029".into())));
        assert_eq!(kind("https://myspace.com/killsorrow/music"), None);
    }

    #[test]
    fn song_button() {
        let line = r#"<button class="playBtn" data-song-id="93388656" data-title="Of weakened soul..." data-artist-name="Killsorrow" data-artist-display-text="<a href=&quot;/k&quot;>" data-hls-stream-url="https://x.myspacecdn.com/a.m3u8" data-duration="250" data-youtube-id="">"#;
        assert_eq!(attr(line, "artist-name").as_deref(), Some("Killsorrow"));
        assert_eq!(attr(line, "youtube-id"), None);
        let f = formats(attr(line, "hls-stream-url"), attr(line, "http-stream-url"), true, None, None);
        assert_eq!(f.len(), 1);
        assert!(f[0].is_audio_only());
    }
}
