//! hearthis.at tracks (`hearthis.at/<artist>/<track>/[<secret>/]`) and artists' track lists, through the
//! `api-v2.hearthis.at` mirror of each page. A track streams as MP3; a download the artist allows is offered too.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const RESERVED: &[&str] = &[
    "search", "categories", "charts", "explore", "login", "signup", "register", "upload", "settings", "about", "contact",
    "imprint", "terms", "privacy", "blog", "faq", "app", "apps", "pro", "live", "podcasts", "playlists", "messages", "feed",
    "genres", "events", "partner", "api", "embed", "set", "mixes",
];

pub fn matches(url: &str) -> bool {
    let p = path_parts(url);
    host(url) == "hearthis.at" && (1..=3).contains(&p.len()) && !RESERVED.contains(&p[0].as_str())
}

fn api_url(url: &str) -> String {
    let p = path_parts(url);
    format!("https://api-v2.hearthis.at/{}/", p.join("/"))
}

fn track(d: &Value) -> Result<Media> {
    let id = jstr(d, &["id"]).ok_or_else(|| ExtractError::unavailable("hearthis.at: track not found"))?;
    let mut formats = Vec::new();
    if let Some(u) = jstr(d, &["stream_url"]) {
        let mut f = Format::http("mp3", &u, "mp3").audio_only("mp3");
        f.preference = Some(0);
        formats.push(f);
    }
    // The file the artist offers for download (often WAV or FLAC).
    if jstr(d, &["downloadable"]).as_deref() == Some("1") {
        if let (Some(u), Some(name)) = (jstr(d, &["download_url"]), jstr(d, &["download_filename"])) {
            if let Some(ext) = url_ext(&format!("x/{name}")).filter(|e| matches!(e.as_str(), "mp3" | "wav" | "flac" | "aiff" | "aif" | "m4a" | "ogg")) {
                let codec = if ext == "wav" || ext.starts_with("aif") { "pcm" } else { &ext };
                let mut f = Format::http(&ext, &u, &ext).audio_only(codec);
                f.preference = Some(1);
                formats.push(f);
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("hearthis.at offers no stream of this track"));
    }
    let ts = jnum(d, &["release_timestamp"]).map(|t| t as i64);
    Ok(Media {
        id,
        title: jstr(d, &["title"]).unwrap_or_else(|| "track".into()),
        extractor: "hearthis.at".into(),
        webpage_url: jstr(d, &["permalink_url"]).unwrap_or_default(),
        uploader: jstr(d, &["user", "username"]),
        uploader_id: jstr(d, &["user", "permalink"]),
        duration: jstr(d, &["duration"]).and_then(|s| s.parse().ok()),
        description: jstr(d, &["description"]).filter(|s| !s.is_empty()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jstr(d, &["playback_count"]).and_then(|s| s.parse().ok()).or_else(|| ju64(d, &["playback_count"])),
        like_count: jstr(d, &["favoritings_count"]).and_then(|s| s.parse().ok()),
        tags: jstr(d, &["genre"]).into_iter().chain(d["tags_arr"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string))).collect(),
        thumbnail: jstr(d, &["artwork_url_retina"]).or_else(|| jstr(d, &["artwork_url"])).or_else(|| jstr(d, &["thumb"])),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let p = path_parts(url);
    if p.len() == 1 {
        let mut entries = Vec::new();
        let mut uploader = None;
        for page in 1..=100 {
            let d = http.get_json(&format!("https://api-v2.hearthis.at/{}/?type=tracks&page={page}&count=50", p[0]), &[]).await?;
            let a = d.as_array().cloned().unwrap_or_default();
            for t in &a {
                uploader = uploader.or_else(|| jstr(t, &["user", "username"]));
                if let Some(u) = jstr(t, &["permalink_url"]) {
                    entries.push(Entry { url: u, id: jstr(t, &["id"]), title: jstr(t, &["title"]), duration: jstr(t, &["duration"]).and_then(|s| s.parse().ok()), uploader: None });
                }
            }
            if a.len() < 50 {
                break;
            }
        }
        if entries.is_empty() {
            return Err(ExtractError::unavailable("hearthis.at: no tracks on this page"));
        }
        return Ok(Extracted::Playlist(Playlist {
            id: p[0].clone(),
            title: uploader.clone().unwrap_or_else(|| p[0].clone()),
            extractor: "hearthis.at:artist".into(),
            webpage_url: format!("https://hearthis.at/{}/", p[0]),
            uploader,
            entries,
        }));
    }
    let d = http.get_json(&api_url(url), &[]).await?;
    if d.is_array() || d.get("id").is_none() {
        return Err(ExtractError::unsupported(url));
    }
    Ok(Extracted::Video(track(&d)?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://hearthis.at/moofi/dr-kreep/"));
        assert!(super::matches("https://hearthis.at/tindalos/0001-tindalos-gnrique/eQd/"));
        assert!(super::matches("https://hearthis.at/moofi/"));
        assert!(!super::matches("https://hearthis.at/search/?q=x"));
        assert_eq!(super::api_url("https://www.hearthis.at/moofi/dr-kreep"), "https://api-v2.hearthis.at/moofi/dr-kreep/");
    }
}
