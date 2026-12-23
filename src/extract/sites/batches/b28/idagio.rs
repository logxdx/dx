//! IDAGIO (classical music streaming, `app.idagio.com[/<lang>]/...`): a track (`/recordings/<id>?trackId=<id>`) is
//! one MP3 from the content API (full tracks only for subscribers; others may get a preview, and some regions are
//! refused: GEO_BLOCKED); recordings (`/recordings/<id>`), albums (`/albums/<slug>`), playlists
//! (`/playlists/<slug>`) and personal playlists (`/playlists/personal/<uuid>`) list their tracks from the metadata
//! API.

use super::common::{re, set_time};
use crate::extract::util::{jnum, jstr, query_param};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Track(String),
    Recording(String),
    Album(String),
    Playlist(String),
    Personal(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?app\.idagio\.com(?:/[a-z]{2})?/(recordings|albums|playlists/personal|playlists)/([\w-]+)").captures(url)?;
    let id = c[2].to_string();
    Some(match &c[1] {
        "recordings" if !id.chars().all(|ch| ch.is_ascii_digit()) => return None,
        "recordings" => match query_param(url.split('#').next().unwrap_or(url), "trackId").filter(|t| !t.is_empty() && t.chars().all(|ch| ch.is_ascii_digit())) {
            Some(t) => Kind::Track(t),
            None => Kind::Recording(id),
        },
        "albums" => Kind::Album(id),
        "playlists/personal" => Kind::Personal(id),
        _ => Kind::Playlist(id),
    })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The names of a recording's performers (conductor, ensembles, soloists).
fn performers(rec: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    out.extend(jstr(rec, &["conductor", "name"]));
    for k in ["ensembles", "soloists"] {
        out.extend(rec[k].as_array().into_iter().flatten().filter_map(|p| jstr(p, &["name"])));
    }
    out.retain(|s| !s.is_empty());
    out
}

async fn track(http: &Http, url: &str, id: &str) -> Result<Media> {
    let (status, info) = http.get_json_status(&format!("https://api.idagio.com/v2.0/metadata/tracks/{id}"), &[]).await.unwrap_or((0, Value::Null));
    if jstr(&info, &["error_code"]).as_deref() == Some("idagio.error.blocked.location") {
        return Err(ExtractError::new("GEO_BLOCKED", "IDAGIO: this track isn't available in your country (try --proxy)"));
    }
    if status == 404 {
        return Err(ExtractError::unavailable("IDAGIO: track not found"));
    }
    let content = http.get_json(&format!("https://api.idagio.com/v1.8/content/track/{id}?quality=0&format=2&client_type=web-4"), &[]).await?;
    let src = jstr(&content, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::login("IDAGIO: this track needs a subscription"))?;
    let r = &info["result"];
    let title = jstr(r, &["piece", "title"]).unwrap_or_else(|| id.to_string());
    let artists = performers(&r["recording"]);
    let composer = jstr(r, &["piece", "workpart", "work", "composer", "name"]);
    let mut tags: Vec<String> = ["genre", "subgenre"].iter().filter_map(|g| jstr(r, &["piece", "workpart", "work", g, "title"])).collect();
    tags.retain(|t| !t.is_empty());
    let mut m = Media {
        id: id.to_string(),
        title,
        extractor: "IdagioTrack".into(),
        webpage_url: url.to_string(),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        channel: composer,
        duration: jnum(r, &["duration"]),
        tags,
        formats: vec![Format::http("mp3", &src, "mp3").audio_only("mp3")],
        ..Default::default()
    };
    set_time(&mut m, jnum(r, &["recording", "created_at"]).map(|t| (t / 1000.0) as i64));
    Ok(m)
}

/// An id given as a number or a string.
fn id_str(v: &Value) -> Option<String> {
    v.as_u64().map(|n| n.to_string()).or_else(|| v.as_str().filter(|s| !s.is_empty()).map(str::to_string))
}

/// The track entries of a recording, album or playlist.
fn entries(info: &Value) -> Vec<Entry> {
    info["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let id = id_str(&t["id"])?;
            let rec = id_str(&t["recording"]["id"])?;
            Some(Entry {
                url: format!("https://app.idagio.com/recordings/{rec}?trackId={id}"),
                title: jstr(t, &["piece", "title"]),
                duration: jnum(t, &["duration"]),
                id: Some(id),
                ..Default::default()
            })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (api, id, extractor) = match &k {
        Kind::Track(id) => return Ok(Extracted::Video(track(http, url, id).await?)),
        Kind::Recording(id) => (format!("https://api.idagio.com/v2.0/metadata/recordings/{id}"), id, "IdagioRecording"),
        Kind::Album(id) => (format!("https://api.idagio.com/v2.0/metadata/albums/{id}"), id, "IdagioAlbum"),
        Kind::Playlist(id) => (format!("https://api.idagio.com/v2.0/playlists/{id}"), id, "IdagioPlaylist"),
        Kind::Personal(id) => (format!("https://api.idagio.com/v1.0/personal-playlists/{id}"), id, "IdagioPersonalPlaylist"),
    };
    let v = http.get_json(&api, &[]).await.map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("IDAGIO: not found") } else { e })?;
    let r = &v["result"];
    let (title, uploader) = match &k {
        Kind::Recording(_) => (jstr(r, &["work", "title"]), Some(performers(r).join(", ")).filter(|s| !s.is_empty())),
        Kind::Album(_) => (
            jstr(r, &["title"]),
            Some(r["participants"].as_array().into_iter().flatten().filter_map(|p| jstr(p, &["name"])).collect::<Vec<_>>().join(", ")).filter(|s| !s.is_empty()),
        ),
        Kind::Playlist(_) => (jstr(r, &["title"]), jstr(r, &["curator", "name"])),
        _ => (jstr(r, &["title"]), jstr(r, &["user_id"])),
    };
    let pid = match &k {
        Kind::Album(_) | Kind::Playlist(_) => jstr(r, &["id"]).unwrap_or_else(|| id.clone()),
        _ => id.clone(),
    };
    Ok(Extracted::Playlist(Playlist {
        title: title.unwrap_or_else(|| id.clone()),
        id: pid,
        extractor: extractor.into(),
        webpage_url: url.to_string(),
        uploader,
        entries: entries(r),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(kind("https://app.idagio.com/recordings/30576934?trackId=30576943"), Some(Kind::Track("30576943".into())));
        assert_eq!(kind("https://app.idagio.com/de/recordings/20514467?trackId=20514478&utm_source=pcl"), Some(Kind::Track("20514478".into())));
        assert_eq!(kind("https://app.idagio.com/recordings/30576934"), Some(Kind::Recording("30576934".into())));
        assert_eq!(
            kind("https://app.idagio.com/albums/elgar-enigma-variations-in-the-south-serenade-for-strings"),
            Some(Kind::Album("elgar-enigma-variations-in-the-south-serenade-for-strings".into()))
        );
        assert_eq!(kind("https://app.idagio.com/de/playlists/piano-music-for-an-autumn-day"), Some(Kind::Playlist("piano-music-for-an-autumn-day".into())));
        assert_eq!(
            kind("https://app.idagio.com/playlists/personal/99dad72e-7b3a-45a4-b216-867c08046ed8"),
            Some(Kind::Personal("99dad72e-7b3a-45a4-b216-867c08046ed8".into()))
        );
        assert_eq!(kind("https://app.idagio.com/browse"), None);
        let e = entries(&json!({"tracks":[{"id":1,"recording":{"id":2},"piece":{"title":"P"}},{"id":3},{"id":"4","recording":{"id":"5"}}]}));
        assert_eq!(e.len(), 2);
        assert_eq!(e[1].url, "https://app.idagio.com/recordings/5?trackId=4");
        assert_eq!(e[0].url, "https://app.idagio.com/recordings/2?trackId=1");
        assert_eq!(performers(&json!({"conductor":{"name":"A"},"ensembles":[{"name":"B"}],"soloists":[]})), vec!["A", "B"]);
    }
}
