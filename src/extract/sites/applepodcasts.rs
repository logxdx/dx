//! Apple Podcasts (`podcasts.apple.com/<cc>/podcast/<name>/id<show>[?i=<episode>]`). An episode is read from the
//! page's `serialized-server-data` (as yt-dlp does), or else from the iTunes lookup API's latest episodes; a show is
//! the RSS feed the lookup API names, as a playlist.

use crate::extract::util::{date_from_unix, jnum, jstr, json_at, query_param, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let h = crate::extract::util::host(url);
    (h == "podcasts.apple.com" || h == "itunes.apple.com") && url.contains("/podcast/") && (show_id(url).is_some() || episode_id(url).is_some())
}

fn show_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/id(\d+)").unwrap());
    let path = url.split(['?', '#']).next()?;
    re.captures(path).map(|c| c[1].to_string())
}

fn episode_id(url: &str) -> Option<String> {
    query_param(url, "i").filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_digit()))
}

fn artwork(a: &Value) -> Option<String> {
    let t = jstr(a, &["template"])?;
    let w = jnum(a, &["width"]).unwrap_or(1400.0) as u32;
    let h = jnum(a, &["height"]).unwrap_or(1400.0) as u32;
    Some(t.replace("{w}", &w.to_string()).replace("{h}", &h.to_string()).replace("{f}", "jpg").replace("{c}", "bb"))
}

fn audio_format(url: &str) -> Format {
    let ext = url_ext(url).filter(|e| matches!(e.as_str(), "mp3" | "m4a" | "aac" | "mp4" | "m4v" | "mov" | "ogg" | "opus")).unwrap_or_else(|| "mp3".into());
    let f = Format::http(&ext, url, &ext);
    match ext.as_str() {
        "mp4" | "m4v" | "mov" => f,
        "mp3" => f.audio_only("mp3"),
        "m4a" | "aac" => f.audio_only("aac"),
        _ => f.audio_only(&ext),
    }
}

/// The episode in the page's server data.
fn from_page(html: &str, id: &str, page_url: &str) -> Option<Media> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<script [^>]*\bid=["']serialized-server-data["'][^>]*>"#).unwrap());
    let data = json_at(html, re.find(html)?.end())?;
    let mut found = Vec::new();
    crate::extract::util::find_objects_with(&data, "playAction", &mut found);
    let m = found
        .into_iter()
        .find(|m| jstr(m, &["id"]).or_else(|| jstr(m, &["adamId"])).as_deref() == Some(id) && jstr(m, &["playAction", "episodeOffer", "streamUrl"]).is_some())?;
    let stream = jstr(m, &["playAction", "episodeOffer", "streamUrl"])?;
    let ts = jstr(m, &["releaseDate"]).and_then(|d| unix_from_iso(&d));
    let thumb = artwork(&m["episodeArtwork"])
        .or_else(|| artwork(&m["playAction"]["episodeOffer"]["episodeArtwork"]))
        .or_else(|| artwork(&m["playAction"]["episodeOffer"]["artwork"]))
        .or_else(|| crate::extract::util::meta(html, &["og:image"]));
    Some(Media {
        id: id.to_string(),
        title: jstr(m, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "apple:podcasts".into(),
        webpage_url: page_url.to_string(),
        description: jstr(m, &["summary"]).map(|s| super::feed::clean_html(&s)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(m, &["duration"]),
        channel: jstr(m, &["showTitle"]),
        channel_id: jstr(m, &["showAdamId"]),
        uploader: jstr(m, &["channelName"]).or_else(|| jstr(m, &["showTitle"])),
        age_limit: m["isExplicit"].as_bool().map(|e| if e { 18 } else { 0 }),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats: vec![audio_format(&stream)],
        ..Default::default()
    })
}

/// The episode among the show's latest 200 in the iTunes lookup API.
async fn from_lookup(http: &Http, show: &str, id: &str, page_url: &str) -> Result<Media> {
    let d = http.get_json(&format!("https://itunes.apple.com/lookup?id={show}&entity=podcastEpisode&limit=200"), &[]).await?;
    let r = d["results"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| jstr(r, &["trackId"]).as_deref() == Some(id))
        .ok_or_else(|| ExtractError::unavailable("Apple Podcasts: episode not found (the page didn't load and it isn't among the show's latest 200)"))?;
    let url = jstr(r, &["episodeUrl"]).ok_or_else(|| ExtractError::unavailable("Apple Podcasts: no audio for this episode"))?;
    let ts = jstr(r, &["releaseDate"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(r, &["artworkUrl600"]).or_else(|| jstr(r, &["artworkUrl160"]));
    Ok(Media {
        id: id.to_string(),
        title: jstr(r, &["trackName"]).unwrap_or_else(|| id.to_string()),
        extractor: "apple:podcasts".into(),
        webpage_url: page_url.to_string(),
        description: jstr(r, &["description"]).or_else(|| jstr(r, &["shortDescription"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(r, &["trackTimeMillis"]).map(|ms| ms / 1000.0),
        channel: jstr(r, &["collectionName"]),
        channel_id: Some(show.to_string()),
        uploader: jstr(r, &["artistName"]).or_else(|| jstr(r, &["collectionName"])),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats: vec![audio_format(&url)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let show = show_id(url);
    if let Some(id) = episode_id(url) {
        // The page may answer 500 now and then (yt-dlp#17266): the lookup API is the fallback.
        if let Ok((page_url, html)) = http.get_text(url, &[]).await {
            if let Some(m) = from_page(&html, &id, &page_url) {
                return Ok(Extracted::Video(m));
            }
        }
        let show = show.ok_or_else(|| ExtractError::parse("Apple Podcasts: episode not in the page, and the link names no show"))?;
        return Ok(Extracted::Video(from_lookup(http, &show, &id, url).await?));
    }
    let show = show.ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://itunes.apple.com/lookup?id={show}&entity=podcast"), &[]).await?;
    let r = d["results"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("Apple Podcasts: no such show"))?;
    let feed_url = jstr(r, &["feedUrl"])
        .ok_or_else(|| ExtractError::unavailable("Apple Podcasts: this show has no public feed (Apple subscription only)"))?;
    let feed = super::feed::fetch(http, &feed_url).await?;
    let mut pl = super::feed::playlist(&feed_url, &feed, "apple:podcasts");
    pl.id = show;
    pl.webpage_url = url.split('?').next().unwrap_or(url).to_string();
    if let Some(t) = jstr(r, &["collectionName"]) {
        pl.title = t;
    }
    pl.uploader = pl.uploader.or_else(|| jstr(r, &["artistName"]));
    Ok(Extracted::Playlist(pl))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://podcasts.apple.com/us/podcast/207-whitney-webb-returns/id1135137367?i=1000482637777"));
        assert!(super::matches("https://podcasts.apple.com/podcast/207-whitney-webb-returns?i=1000482637777"));
        assert!(super::matches("https://podcasts.apple.com/us/podcast/the-daily/id1200361736"));
        assert!(!super::matches("https://podcasts.apple.com/us/browse"));
        assert_eq!(super::show_id("https://podcasts.apple.com/us/podcast/x/id1200361736?uo=4").as_deref(), Some("1200361736"));
        assert_eq!(super::episode_id("https://podcasts.apple.com/podcast/id1?i=1000482637777").as_deref(), Some("1000482637777"));
    }
}
