//! Monstercat releases (`monstercat.com/release/<UPC or catalogue id>`): the release page's track table names each
//! track's release and track ids; `api/release/<release>/track-stream/<track>` redirects to the 320 kbit/s MP3.
//! The release is a playlist; each track is the release page with `#dx-item=<track id>`.

use super::common::{clean_html, item_link, re, search, split_item};
use crate::extract::util::{html_unescape, parse_duration};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use std::sync::OnceLock;

fn release_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://www\.monstercat\.com/release/(\d{12}|MC[A-Z]+\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    release_id(url).is_some()
}

#[derive(Debug, Default)]
struct Track {
    number: Option<u32>,
    title: String,
    artists: Vec<String>,
    release_id: String,
    track_id: String,
    duration: Option<f64>,
}

fn tracks(html: &str) -> Vec<Track> {
    static ROW: OnceLock<regex::Regex> = OnceLock::new();
    static ARTIST: OnceLock<regex::Regex> = OnceLock::new();
    let table = html.find("table table-small").map(|i| &html[i..]).unwrap_or("");
    let table = table.find("</table>").map(|j| &table[..j]).unwrap_or(table);
    re(&ROW, r"(?s)<tr[^<]*>(.*?)</tr>")
        .captures_iter(table)
        .filter_map(|c| {
            let row = &c[1];
            let track_id = search(row, &[r#"btn-play[^>]*data-track-id="([^"]+)""#, r#"data-track-id="([^"]+)"[^>]*btn-play"#])?;
            let release_id = search(row, &[r#"btn-play[^>]*data-release-id="([^"]+)""#, r#"data-release-id="([^"]+)""#])?;
            let cell = search(row, &[r#"(?s)<div class="d-inline-flex flex-column">(.*?)</div>"#]).unwrap_or_default();
            let title = clean_html(cell.split("<span").next().unwrap_or(""));
            let artists = re(&ARTIST, r#"(?s)<span class="d-block fs-xxsmall">(.*?)</span>"#)
                .captures_iter(&cell)
                .map(|a| clean_html(&a[1]))
                .filter(|a| !a.is_empty())
                .collect();
            Some(Track {
                number: search(row, &[r#"<td class="py-xsmall"[^>]*>\s*(\d+)\s*<"#]).and_then(|n| n.parse().ok()),
                title,
                artists,
                release_id,
                track_id,
                duration: search(row, &[r#"<td class="width-auto text-center">\s*(\d+:\d\d)\s*<"#]).and_then(|d| parse_duration(&d)),
            })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    let id = release_id(&page).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://www.monstercat.com/release/{id}");
    let (_, html) = http.get_text(&page, &[]).await?;
    let album = search(&html, &[r"(?s)<h1[^>]*>(.*?)</h1>"]).map(|t| clean_html(&t)).unwrap_or_else(|| id.clone());
    let album_artist = search(&html, &[r#"(?s)<p class="h-normal text-uppercase mb-desktop-medium mb-smallish">(.*?)</p>"#]).map(|a| clean_html(&a));
    let release_date = search(&html, &[r"Released\s+([A-Z][a-z]+ \d{1,2}, \d{4})"]).and_then(|d| us_date(&d));
    let list = tracks(&html);
    if let Some(track_id) = item {
        let t = list.into_iter().find(|t| t.track_id == track_id).ok_or_else(|| ExtractError::unavailable("Monstercat: track not on this release"))?;
        let stream = format!("https://www.monstercat.com/api/release/{}/track-stream/{}", t.release_id, t.track_id);
        let mut f = Format::http("mp3", &stream, "mp3").audio_only("mp3");
        f.abr = Some(320.0);
        return Ok(Extracted::Video(Media {
            id: t.track_id.clone(),
            title: html_unescape(&t.title),
            extractor: "monstercat".into(),
            webpage_url: item_link(&page, &t.track_id),
            uploader: t.artists.first().cloned().or(album_artist),
            duration: t.duration,
            upload_date: release_date,
            thumbnail: Some(format!("{page}/cover")),
            playlist: Some(album),
            playlist_id: Some(id),
            playlist_index: t.number.map(|n| n as usize),
            formats: vec![f],
            ..Default::default()
        }));
    }
    if list.is_empty() {
        return Err(ExtractError::unavailable("Monstercat: no playable tracks on this release"));
    }
    Ok(Extracted::Playlist(Playlist {
        entries: list
            .iter()
            .map(|t| Entry {
                url: item_link(&page, &t.track_id),
                id: Some(t.track_id.clone()),
                title: Some(t.title.clone()),
                duration: t.duration,
                uploader: t.artists.first().cloned(),
            })
            .collect(),
        id,
        title: album,
        extractor: "monstercat".into(),
        webpage_url: page,
        uploader: album_artist,
    }))
}

/// `April 15, 2021` as `20210415`.
fn us_date(s: &str) -> Option<String> {
    let c = regex::Regex::new(r"([A-Z][a-z]+) (\d{1,2}), (\d{4})").ok()?.captures(s)?;
    let months = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let m = months.iter().position(|m| *m == &c[1])? + 1;
    Some(format!("{}{m:02}{:02}", &c[3], c[2].parse::<u32>().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_tracks() {
        assert_eq!(release_id("https://www.monstercat.com/release/742779548009").as_deref(), Some("742779548009"));
        assert_eq!(release_id("https://www.monstercat.com/release/MCRAB001").as_deref(), Some("MCRAB001"));
        assert!(!matches("https://www.monstercat.com/artist/noisestorm"));
        let html = r#"<table class="table table-small"><tbody>
            <tr id="track-1"><td class="py-xsmall" width="30px">1</td><td class="py-xsmall fw-600 d-flex flex-align-center">
            <a class="btn-play cursor-pointer mr-small" data-release-id="567f" data-track-id="3cce"><i></i></a>
            <div class="d-inline-flex flex-column">
                Destroy Me <span class="d-block fs-xxsmall">Bad Computer</span>
            </div></td><td class="width-auto text-center">4:00</td></tr></tbody></table>"#;
        let t = tracks(html);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].number, t[0].title.as_str(), t[0].artists[0].as_str()), (Some(1), "Destroy Me", "Bad Computer"));
        assert_eq!((t[0].release_id.as_str(), t[0].track_id.as_str(), t[0].duration), ("567f", "3cce", Some(240.0)));
        assert_eq!(us_date("April 15, 2021").as_deref(), Some("20210415"));
    }
}
