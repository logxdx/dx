//! TED talks (`ted.com/talks/<slug>`, `embed.ted.com/talks/<slug>`), read from the talk page's Next.js data: the HLS
//! ladder (with subtitles) and the MP4 download. A talk TED only hosts on YouTube is handed to the YouTube extractor.
//! Playlists (`ted.com/playlists/<id>/<slug>`) and series (`ted.com/series/<slug>`, one season with `#season_<n>`)
//! list their talks.

use crate::extract::util::{date_from_unix, host, jnum, json_after_re, jstr, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    slug(url).is_some() || list_kind(url).is_some()
}

#[derive(Debug, PartialEq)]
enum ListKind {
    Playlist(String),
    /// Series slug, and the season the link's `#season_<n>` names.
    Series(String, Option<String>),
}

/// A playlist or series link (yt-dlp's TedPlaylist and TedSeries).
fn list_kind(url: &str) -> Option<ListKind> {
    if host(url) != "ted.com" {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    // `/<kind>[/<num>][/lang/<lang>]/<slug>`: the slug is the last segment.
    let kind = p.first()?.as_str();
    let mut rest: Vec<&String> = p.iter().skip(1).collect();
    if kind == "playlists" && rest.first().is_some_and(|s| s.chars().all(|c| c.is_ascii_digit())) && rest.len() > 1 {
        rest.remove(0);
    }
    if rest.first().map(|s| s.as_str()) == Some("lang") {
        rest.drain(..2.min(rest.len()));
    }
    let slug = (*rest.first()?).clone();
    if rest.len() != 1 || !ok(&slug) {
        return None;
    }
    match kind {
        "playlists" => Some(ListKind::Playlist(slug)),
        "series" => {
            let season = url::Url::parse(url)
                .ok()
                .and_then(|u| u.fragment().and_then(|f| f.strip_prefix("season_")).map(str::to_string))
                .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
            Some(ListKind::Series(slug, season))
        }
        _ => None,
    }
}

fn next_data(html: &str) -> Option<Value> {
    static NEXT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let marker = NEXT.get_or_init(|| regex::Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap());
    json_after_re(html, marker)
}

/// The talks of one TED playlist object (`videos.nodes`).
fn playlist_entries(pl: &Value) -> Vec<Entry> {
    pl.pointer("/videos/nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|v| jstr(v, &["__typename"]).as_deref() == Some("Video"))
        .filter_map(|v| {
            Some(Entry {
                url: jstr(v, &["canonicalUrl"])?,
                id: jstr(v, &["id"]),
                title: jstr(v, &["title"]),
                duration: jnum(v, &["duration"]),
                uploader: jstr(v, &["presenterDisplayName"]),
            })
        })
        .collect()
}

fn season_str(v: &Value) -> Option<String> {
    match v.get("seasonNumber")? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

async fn extract_list(http: &Http, url: &str, kind: ListKind) -> Result<Extracted> {
    let page = url.split('#').next().unwrap_or(url);
    let (page_url, html) = http.get_text(page, &[]).await?;
    let next = next_data(&html).ok_or_else(|| ExtractError::parse("TED: no list data in the page"))?;
    let pp = next.pointer("/props/pageProps").cloned().unwrap_or(Value::Null);
    let og_title = meta(&html, &["og:title"]).map(|t| t.replace(" | TED Talks", ""));
    match kind {
        ListKind::Playlist(slug) => {
            let pl = pp.get("playlist").filter(|v| v.is_object()).ok_or_else(|| ExtractError::unavailable("TED: playlist not found"))?;
            Ok(Extracted::Playlist(Playlist {
                id: jstr(pl, &["id"]).unwrap_or(slug),
                title: jstr(pl, &["title"]).or(og_title).unwrap_or_default(),
                extractor: "ted:playlist".into(),
                webpage_url: page_url,
                uploader: jstr(pl, &["author"]),
                entries: playlist_entries(pl),
            }))
        }
        ListKind::Series(slug, season) => {
            let seasons = pp["seasons"].as_array().ok_or_else(|| ExtractError::unavailable("TED: series not found"))?;
            let entries: Vec<Entry> = seasons
                .iter()
                .filter(|s| season.is_none() || season_str(s) == season)
                .flat_map(playlist_entries)
                .collect();
            if season.is_some() && entries.is_empty() {
                return Err(ExtractError::unavailable("TED: this series has no such season"));
            }
            let series_id = jstr(&pp, &["series", "id"]);
            let name = jstr(&pp, &["series", "name"]).or(og_title).unwrap_or(slug.clone());
            let (id, title) = match &season {
                Some(n) => (series_id.map(|i| format!("{i}_{n}")).unwrap_or(format!("{slug}_{n}")), format!("{name} Season {n}")),
                None => (series_id.unwrap_or(slug), name),
            };
            Ok(Extracted::Playlist(Playlist { id, title, extractor: "ted:series".into(), webpage_url: url.to_string(), uploader: None, entries }))
        }
    }
}

fn slug(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "ted.com" | "embed.ted.com" | "embed-ssl.ted.com") {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("talks") {
        return None;
    }
    // `/talks/lang/<lang>/<slug>` is the old form.
    let s = if p.get(1).map(String::as_str) == Some("lang") { p.get(3) } else { p.get(1) }?;
    let s = s.trim_end_matches(".html").to_string();
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then_some(s)
}

/// The talk's player data (an object, or older pages' JSON string).
fn player_data(video: &Value) -> Value {
    match video.get("playerData").or_else(|| video.get("videoPlayerData")) {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => Value::Null,
    }
}

fn formats_from(pd: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(u) = jstr(pd, &["resources", "hls", "stream"]) {
        out.push(Format::hls("hls", &u));
    }
    for r in pd["resources"]["h264"].as_array().into_iter().flatten() {
        let Some(u) = jstr(r, &["file"]) else { continue };
        let br = jnum(r, &["bitrate"]);
        let mut f = Format::http(&format!("h264-{}k", br.unwrap_or(0.0) as u64), &u, "mp4");
        f.tbr = br;
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(kind) = list_kind(url) {
        return extract_list(http, url, kind).await;
    }
    let s = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(&format!("https://www.ted.com/talks/{s}"), &[]).await?;
    let next = next_data(&html).ok_or_else(|| ExtractError::parse("TED: no talk data in the page"))?;
    let video = next.pointer("/props/pageProps/videoData").cloned().ok_or_else(|| ExtractError::unavailable("TED: talk not found"))?;
    let pd = player_data(&video);
    let formats = formats_from(&pd);
    if formats.is_empty() {
        // Talks from partners are only on YouTube (or another host).
        if jstr(&pd, &["external", "service"]).is_some_and(|s| s.eq_ignore_ascii_case("youtube")) {
            if let Some(code) = jstr(&pd, &["external", "code"]) {
                return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={code}") });
            }
        }
        if let Some(u) = jstr(&pd, &["external", "uri"]) {
            return Ok(Extracted::Url { url: u });
        }
        return Err(ExtractError::unavailable("TED has no video for this talk"));
    }
    let id = jstr(&video, &["id"]).unwrap_or(s.clone());
    let ts = jnum(&pd, &["published"]).map(|t| t as i64);
    let thumb = jstr(&pd, &["thumb"]).map(|t| t.split('?').next().unwrap_or(&t).to_string());
    let speaker = jstr(&video, &["presenterDisplayName"]).or_else(|| jstr(&pd, &["speaker"]));
    let title = jstr(&video, &["title"]).or_else(|| jstr(&pd, &["title"])).unwrap_or(s.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "ted".into(),
        webpage_url: jstr(&pd, &["canonical"]).unwrap_or(page_url),
        description: jstr(&video, &["description"]),
        uploader: speaker,
        duration: jnum(&video, &["duration"]).or_else(|| jnum(&pd, &["duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&video, &["viewedCount"]).map(|x| x as u64),
        tags: jstr(&pd, &["targeting", "tag"]).map(|t| t.split(',').map(str::to_string).filter(|t| !t.is_empty()).collect()).unwrap_or_default(),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_player_data() {
        assert_eq!(slug("https://www.ted.com/talks/candace_parker_how_to_find_the_joy").as_deref(), Some("candace_parker_how_to_find_the_joy"));
        assert_eq!(slug("https://embed.ted.com/talks/lang/en/margaret_heffernan_the_dangers_of_willful_blindness.html").as_deref(), Some("margaret_heffernan_the_dangers_of_willful_blindness"));
        assert_eq!(slug("https://www.ted.com/playlists/1/x"), None);
        let v = serde_json::json!({"playerData": r#"{"resources":{"hls":{"stream":"https://hls.ted.com/m.m3u8"},"h264":[{"bitrate":1200,"file":"https://py.tedcdn.com/a-1200k.mp4"}]}}"#});
        let f = formats_from(&player_data(&v));
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "h264-1200k"]);
    }

    #[test]
    fn playlist_and_series_links() {
        assert_eq!(list_kind("https://www.ted.com/playlists/171/the_most_popular_talks_of_all"), Some(ListKind::Playlist("the_most_popular_talks_of_all".into())));
        assert_eq!(list_kind("https://www.ted.com/playlists/lang/fr/the_most_popular_talks_of_all"), Some(ListKind::Playlist("the_most_popular_talks_of_all".into())));
        assert_eq!(list_kind("https://www.ted.com/series/small_thing_big_idea"), Some(ListKind::Series("small_thing_big_idea".into(), None)));
        assert_eq!(list_kind("https://www.ted.com/series/the_way_we_work#season_2"), Some(ListKind::Series("the_way_we_work".into(), Some("2".into()))));
        assert_eq!(list_kind("https://www.ted.com/talks/x"), None);
        assert_eq!(list_kind("https://www.ted.com/playlists"), None);
        assert!(matches("https://www.ted.com/series/the_way_we_work#season_2"));
        let pl = serde_json::json!({"videos": {"nodes": [
            {"__typename": "Video", "id": "66", "title": "Do schools kill creativity?", "canonicalUrl": "https://www.ted.com/talks/sir_ken_robinson_do_schools_kill_creativity", "duration": 1151},
            {"__typename": "Ad"}
        ]}});
        let e = playlist_entries(&pl);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].id.as_deref(), Some("66"));
        assert_eq!(season_str(&serde_json::json!({"seasonNumber": "6"})).as_deref(), Some("6"));
    }
}
