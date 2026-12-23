//! Neko Hacker albums (yt-dlp's NekoHacker): `nekohacker.com/<album>/`. The page's Sonaar player lists the
//! tracks as `<li data-audiopath=... data-tracktitle=...>` items; the album becomes a playlist whose entries
//! (`<page>#dx-item=<track id>`) are read back from the same page. A page without a player but with an embed is
//! handed to the generic page scan (Spotify embeds are refused, as yt-dlp does).

use super::common::{attrs, js_object_after, rx};
use crate::extract::util::{enc, parse_duration, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

const ITEM: &str = "#dx-item=";

fn album_id(url: &str) -> Option<String> {
    let c = rx(r"^https?://(?:www\.)?nekohacker\.com/([\w-]+)").captures(url)?;
    let id = c[1].to_string();
    (!id.starts_with("free-dl")).then_some(id)
}

pub fn matches(url: &str) -> bool {
    album_id(url).is_some()
}

#[derive(Debug, Clone, PartialEq)]
struct Track {
    id: String,
    url: String,
    title: String,
    album: Option<String>,
    duration: Option<f64>,
    release_date: Option<String>,
}

fn tracks(html: &str) -> Vec<Track> {
    let mut out = Vec::new();
    for m in rx(r"(?i)<li[^>]+data-audiopath[^>]+>").find_iter(html) {
        let a = attrs(m.as_str());
        let Some(url) = a.get("data-audiopath").filter(|u| u.starts_with("http")) else { continue };
        let id = a.get("data-trackid").cloned().unwrap_or_else(|| (out.len() + 1).to_string());
        let date = a.get("data-releasedate").map(|d| d.replace('.', "")).and_then(|d| rx(r"^\d{8}").find(&d).map(|m| m.as_str().to_string()));
        out.push(Track {
            id,
            url: url.clone(),
            title: a.get("data-tracktitle").cloned().unwrap_or_default(),
            album: a.get("data-albumtitle").cloned().filter(|s| !s.is_empty()),
            duration: a.get("data-tracktime").and_then(|t| parse_duration(t)),
            release_date: date,
        });
    }
    out
}

fn artwork(html: &str) -> Option<String> {
    js_object_after(html, r"var srp_player_params_[\da-f]+\s*=")?["artwork"].as_str().filter(|s| s.starts_with("http")).map(str::to_string)
}

fn track_media(page: &str, t: &Track, n: usize, thumb: Option<String>) -> Media {
    let ext = url_ext(&t.url).unwrap_or_else(|| "mp3".into());
    let mut f = Format::http(&ext, &t.url, &ext);
    f.vcodec = Some("none".into());
    if ext == "mp3" {
        f.acodec = Some("mp3".into());
    }
    Media {
        id: t.id.clone(),
        title: if t.title.is_empty() { format!("Track {n}") } else { t.title.clone() },
        extractor: "NekoHacker".into(),
        webpage_url: page.into(),
        uploader: Some("Neko Hacker".into()),
        duration: t.duration,
        upload_date: t.release_date.clone(),
        thumbnail: thumb,
        playlist: t.album.clone(),
        playlist_index: Some(n),
        formats: vec![f],
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = album_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, item) = match url.split_once(ITEM) {
        Some((p, i)) => (p.to_string(), Some(i.to_string())),
        None => (url.to_string(), None),
    };
    let (_, html) = http.get_text(&page, &[]).await?;
    let list = tracks(&html);
    if list.is_empty() {
        let iframe = rx(r"(?is)<iframe\b[^>]*>").find_iter(&html).filter_map(|m| attrs(m.as_str()).get("src").cloned()).find(|s| s.starts_with("http"));
        return match iframe {
            Some(s) if rx(r"^https?://(?:\w+\.)?spotify\.com/").is_match(&s) => Err(ExtractError::new("UNSUPPORTED_URL", "Neko Hacker: this page only has a Spotify embed, which is not supported")),
            Some(s) => Ok(Extracted::Url { url: s }),
            None => Err(ExtractError::unavailable("Neko Hacker: no playlist or embed on this page")),
        };
    }
    let thumb = artwork(&html);
    if let Some(item) = item {
        let (n, t) = list.iter().enumerate().find(|(_, t)| t.id == item).ok_or_else(|| ExtractError::unavailable(format!("Neko Hacker: track {item} is no longer on the page")))?;
        return Ok(Extracted::Video(track_media(&page, t, n + 1, thumb)));
    }
    Ok(Extracted::Playlist(Playlist {
        title: list[0].album.clone().unwrap_or_else(|| id.clone()),
        id,
        extractor: "NekoHacker".into(),
        webpage_url: page.clone(),
        uploader: Some("Neko Hacker".into()),
        entries: list
            .iter()
            .map(|t| Entry {
                url: format!("{}{ITEM}{}", page, enc(&t.id)),
                id: Some(t.id.clone()),
                title: Some(t.title.clone()),
                duration: t.duration,
                uploader: Some("Neko Hacker".into()),
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_tracks() {
        assert_eq!(album_id("https://nekohacker.com/nekoverse/").as_deref(), Some("nekoverse"));
        assert!(!matches("https://nekohacker.com/free-dl/"));
        let h = r#"<ul class="srp_list"><li class="sr-playlist-item" data-audiopath="https://nekohacker.com/wp-content/uploads/2022/11/01-Spaceship.mp3" data-albumTitle="Nekoverse" data-releasedate="2022.11.01 Release" data-trackTitle="Spaceship" data-trackID="1712" data-trackTime="3:15"><div></div></li>
<li class="sr-playlist-item" data-audiopath="https://nekohacker.com/wp-content/uploads/2022/11/02-City-Runner.mp3" data-albumTitle="Nekoverse" data-trackTitle="City Runner" data-trackID="1713" data-trackTime="4:01"></li></ul>
<script>var srp_player_params_6b2bb8b2cc817 = {"title":"","artwork":"https:\/\/nekohacker.com\/a.jpg"};</script>"#;
        let t = tracks(h);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].id, "1712");
        assert_eq!(t[0].title, "Spaceship");
        assert_eq!(t[0].album.as_deref(), Some("Nekoverse"));
        assert_eq!(t[0].duration, Some(195.0));
        assert_eq!(t[0].release_date.as_deref(), Some("20221101"));
        assert_eq!(t[1].release_date, None);
        assert_eq!(artwork(h).as_deref(), Some("https://nekohacker.com/a.jpg"));
        let m = track_media("https://nekohacker.com/nekoverse/", &t[1], 2, None);
        assert_eq!((m.formats[0].ext.as_str(), m.playlist_index), ("mp3", Some(2)));
    }
}
