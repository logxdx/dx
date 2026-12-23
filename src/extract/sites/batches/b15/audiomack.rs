//! Audiomack songs (`audiomack.com/<artist>/song/<slug>`, the older `audiomack.com/song/<artist>/<slug>`) and albums
//! (`audiomack.com/<artist>/album/<slug>`, `audiomack.com/album/<artist>/<slug>`) through `api.audiomack.com/v1`, with
//! requests signed as the web player signs them (OAuth 1.0 HMAC-SHA1 with the web app's public consumer key, no user
//! token). The stream link comes from `music/play/<id>`: the regular MP3 and, when there is one, the HQ rendition.

use super::common::{b64, hmac_sha1, oauth_enc};
use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://api.audiomack.com/v1";
const CONSUMER_KEY: &str = "audiomack-web";
const CONSUMER_SECRET: &str = "bd8a07e9f23fbe9d808646b730f89b8e";

#[derive(Debug, PartialEq)]
enum Kind {
    /// Artist slug, song slug.
    Song(String, String),
    /// Artist slug, album slug, and a track's song id (from `#dx-item=`).
    Album(String, String, Option<String>),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "audiomack.com" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_');
    let (what, artist, slug) = match p.as_slice() {
        [w @ ("song" | "album"), artist, slug] => (*w, *artist, *slug),
        [artist, w @ ("song" | "album"), slug] => (*w, *artist, *slug),
        _ => return None,
    };
    if !ok(artist) || !ok(slug) {
        return None;
    }
    let item = url.split_once("#dx-item=").map(|(_, i)| i.to_string()).filter(|i| i.chars().all(|c| c.is_ascii_digit()) && !i.is_empty());
    Some(match what {
        "song" => Kind::Song(artist.into(), slug.into()),
        _ => Kind::Album(artist.into(), slug.into(), item),
    })
}

fn nonce() -> String {
    use md5::{Digest, Md5};
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    Md5::digest(format!("{t}:{:p}", &t).as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// `url?params` signed with the web app's consumer key (OAuth 1.0, HMAC-SHA1, no token).
fn signed_url(method: &str, url: &str, params: &[(&str, &str)], ts: u64, nonce: &str) -> String {
    let ts = ts.to_string();
    let mut all: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    all.extend([
        ("oauth_consumer_key".to_string(), CONSUMER_KEY.to_string()),
        ("oauth_nonce".to_string(), nonce.to_string()),
        ("oauth_signature_method".to_string(), "HMAC-SHA1".to_string()),
        ("oauth_timestamp".to_string(), ts),
        ("oauth_version".to_string(), "1.0".to_string()),
    ]);
    let mut enc: Vec<(String, String)> = all.iter().map(|(k, v)| (oauth_enc(k), oauth_enc(v))).collect();
    enc.sort();
    let norm = enc.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    let base = format!("{method}&{}&{}", oauth_enc(url), oauth_enc(&norm));
    let sig = b64(&hmac_sha1(format!("{CONSUMER_SECRET}&").as_bytes(), base.as_bytes()));
    format!("{url}?{norm}&oauth_signature={}", oauth_enc(&sig))
}

async fn api(http: &Http, path: &str, params: &[(&str, &str)]) -> Result<Value> {
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let u = signed_url("GET", &format!("{API}/{path}"), params, ts, &nonce());
    let (status, v) = http.get_json_status(&u, &[("Referer", "https://audiomack.com/")]).await?;
    if status >= 400 {
        let msg = jstr(&v, &["message"]).unwrap_or_else(|| format!("answered {status}"));
        return Err(if status == 404 {
            ExtractError::unavailable(format!("Audiomack: {msg}"))
        } else {
            ExtractError::new("HTTP_STATUS", format!("Audiomack API: {msg}"))
        });
    }
    Ok(v)
}

async fn formats(http: &Http, song_id: &str, album_id: Option<&str>) -> Result<Vec<Format>> {
    let mut out: Vec<Format> = Vec::new();
    for hq in [true, false] {
        let mut params = vec![("environment", "desktop-web")];
        if hq {
            params.push(("hq", "true"));
        }
        if let Some(a) = album_id {
            params.push(("album_id", a));
        }
        let v = match api(http, &format!("music/play/{song_id}"), &params).await {
            Ok(v) => v,
            Err(e) if out.is_empty() && !hq => return Err(e),
            Err(_) => continue,
        };
        let Some(u) = jstr(&v, &["signedUrl"]) else { continue };
        let path = u.split('?').next().unwrap_or(&u).to_string();
        if out.iter().any(|f| f.url.split('?').next() == Some(path.as_str())) {
            continue;
        }
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp3".into());
        let codec = if ext == "mp3" { "mp3" } else { "aac" };
        let id = if hq { "hq" } else { "std" };
        let mut f = Format::http(id, &u, &ext).audio_only(codec);
        f.preference = Some(if hq { 1 } else { 0 });
        if path.contains("/hq/") || hq && ext != "mp3" {
            f.format_note = Some("HQ".into());
        }
        out.push(f);
    }
    if out.is_empty() {
        return Err(ExtractError::unavailable("Audiomack gave no stream for this song"));
    }
    Ok(out)
}

fn check(r: &Value) -> Result<()> {
    if r["geo_restricted"].as_bool() == Some(true) {
        return Err(ExtractError::new("GEO_BLOCKED", "Audiomack: this song is not available in your country"));
    }
    Ok(())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Song(artist, slug) => {
            let d = api(http, &format!("music/song/{artist}/{slug}"), &[]).await?;
            let r = &d["results"];
            check(r)?;
            let id = r["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(r, &["id"])).ok_or_else(|| ExtractError::unavailable("Audiomack: no such song"))?;
            let formats = formats(http, &id, None).await?;
            let ts = jstr(r, &["released"]).or_else(|| jstr(r, &["uploaded"])).and_then(|t| t.parse::<i64>().ok());
            Ok(Extracted::Video(Media {
                id,
                title: jstr(r, &["title"]).unwrap_or(slug.clone()),
                extractor: "audiomack".into(),
                webpage_url: format!("https://audiomack.com/{artist}/song/{slug}"),
                uploader: jstr(r, &["artist"]),
                uploader_id: jstr(r, &["uploader", "url_slug"]),
                description: jstr(r, &["description"]).filter(|d| !d.is_empty()),
                duration: jstr(r, &["duration"]).and_then(|d| d.parse().ok()).or_else(|| jnum(r, &["duration"])),
                thumbnail: jstr(r, &["image"]),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                view_count: r["stats"]["plays-raw"].as_u64(),
                tags: jstr(r, &["genre"]).into_iter().collect(),
                formats,
                ..Default::default()
            }))
        }
        Kind::Album(artist, slug, item) => {
            let d = api(http, &format!("music/album/{artist}/{slug}"), &[]).await?;
            let r = &d["results"];
            let album_id = r["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(r, &["id"])).unwrap_or_else(|| slug.clone());
            let page = format!("https://audiomack.com/{artist}/album/{slug}");
            let tracks = r["tracks"].as_array().cloned().unwrap_or_default();
            let song_id = |t: &Value| t["song_id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(t, &["song_id"])).or_else(|| jstr(t, &["id"]));
            if let Some(want) = item {
                let (i, t) = tracks
                    .iter()
                    .enumerate()
                    .find(|(_, t)| song_id(t).as_deref() == Some(want.as_str()))
                    .ok_or_else(|| ExtractError::unavailable("Audiomack: this track is no longer on the album"))?;
                check(t)?;
                let formats = formats(http, &want, Some(&album_id)).await?;
                let ts = jstr(t, &["released"]).and_then(|t| t.parse::<i64>().ok());
                return Ok(Extracted::Video(Media {
                    id: want.clone(),
                    title: jstr(t, &["title"]).unwrap_or(want.clone()),
                    extractor: "audiomack".into(),
                    webpage_url: format!("{page}#dx-item={want}"),
                    uploader: jstr(t, &["artist"]).or_else(|| jstr(r, &["artist"])),
                    duration: jstr(t, &["duration"]).and_then(|d| d.parse().ok()),
                    thumbnail: jstr(r, &["image"]),
                    timestamp: ts,
                    upload_date: ts.map(date_from_unix),
                    playlist: jstr(r, &["title"]),
                    playlist_id: Some(album_id),
                    playlist_index: Some(i + 1),
                    playlist_count: Some(tracks.len()),
                    formats,
                    ..Default::default()
                }));
            }
            let entries = tracks
                .iter()
                .filter_map(|t| {
                    let id = song_id(t)?;
                    Some(Entry {
                        url: format!("{page}#dx-item={id}"),
                        title: jstr(t, &["title"]),
                        duration: jstr(t, &["duration"]).and_then(|d| d.parse().ok()),
                        uploader: jstr(t, &["artist"]),
                        id: Some(id),
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: album_id,
                title: jstr(r, &["title"]).unwrap_or(slug),
                extractor: "audiomack:album".into(),
                webpage_url: page,
                uploader: jstr(r, &["artist"]),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("http://www.audiomack.com/song/roosh-williams/extraordinary"), Some(Kind::Song("roosh-williams".into(), "extraordinary".into())));
        assert_eq!(kind("https://audiomack.com/roosh-williams/song/extraordinary"), Some(Kind::Song("roosh-williams".into(), "extraordinary".into())));
        assert_eq!(
            kind("http://www.audiomack.com/album/flytunezcom/tha-tour-part-2-mixtape"),
            Some(Kind::Album("flytunezcom".into(), "tha-tour-part-2-mixtape".into(), None))
        );
        assert_eq!(
            kind("https://audiomack.com/fakeshoredrive/album/ppp-pistol-p-project#dx-item=837576"),
            Some(Kind::Album("fakeshoredrive".into(), "ppp-pistol-p-project".into(), Some("837576".into())))
        );
        assert_eq!(kind("https://audiomack.com/roosh-williams"), None);
        assert_eq!(kind("https://audiomack.com/roosh-williams/playlist/x"), None);
    }

    #[test]
    fn signing() {
        // The signature computed independently (Python hmac/base64) for the same request.
        let u = signed_url("GET", "https://api.audiomack.com/v1/music/play/310086", &[("environment", "desktop-web")], 1700000000, "abc");
        assert_eq!(
            u,
            "https://api.audiomack.com/v1/music/play/310086?environment=desktop-web&oauth_consumer_key=audiomack-web&oauth_nonce=abc&oauth_signature_method=HMAC-SHA1&oauth_timestamp=1700000000&oauth_version=1.0&oauth_signature=rViXUIGTIw58q3KzvtIXwSeFfgY%3D"
        );
    }
}
