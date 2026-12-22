//! Yandex Music (`music.yandex.{ru,kz,ua,by,com}`): tracks (the MP3 the web player gets: a download-info link, then a
//! file path signed with the player's MD5 salt), and albums, playlists and an artist's tracks or albums as lists.
//!
//! The site's old `/handlers/*.jsx` endpoints (what yt-dlp calls) now redirect to the home page, so the metadata comes
//! from the web app's current API, `api.music.yandex.net`, which answers the same track/album objects. The service is
//! only offered in some countries: elsewhere the API answers 451, reported as GEO_BLOCKED.

use crate::extract::util::{jnum, jstr, ju64};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;

const API: &str = "https://api.music.yandex.net";

#[derive(Debug, PartialEq)]
enum Kind {
    Track { album: String, track: String },
    Album(String),
    Playlist { user: String, id: String },
    ArtistTracks(String),
    ArtistAlbums(String),
}

fn kind(url: &str) -> Option<Kind> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^https?://music\.yandex\.(?:ru|kz|ua|by|com)/(?:album/(\d+)(?:/track/(\d+))?|users/([^/?#]+)/playlists/(\d+)|artist/(\d+)/(tracks|albums))",
        )
        .unwrap()
    });
    let c = re.captures(url)?;
    let g = |i| c.get(i).map(|m: regex::Match| m.as_str().to_string());
    Some(if let Some(album) = g(1) {
        match g(2) {
            Some(track) => Kind::Track { album, track },
            None => Kind::Album(album),
        }
    } else if let (Some(user), Some(id)) = (g(3), g(4)) {
        Kind::Playlist { user, id }
    } else if g(6).as_deref() == Some("tracks") {
        Kind::ArtistTracks(g(5)?)
    } else {
        Kind::ArtistAlbums(g(5)?)
    })
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn api(http: &Http, path: &str) -> Result<Value> {
    let (status, v) = http.get_json_status(&format!("{API}{path}"), &[("X-Yandex-Music-Client", "YandexMusicWebNext/1.0.0")]).await?;
    if status == 451 {
        return Err(ExtractError::new("GEO_BLOCKED", "Yandex Music is not available in your country (try --proxy)"));
    }
    if v["result"]["type"] == "captcha" || v.get("captcha").is_some() {
        return Err(ExtractError::blocked("music.yandex.ru"));
    }
    if let Some(e) = v.get("error") {
        let name = jstr(e, &["name"]).or_else(|| e.as_str().map(str::to_string)).unwrap_or_default();
        return Err(if status == 404 || name.contains("not-found") {
            ExtractError::unavailable(format!("Yandex Music: not found ({name})"))
        } else {
            ExtractError::parse(format!("Yandex Music said: {name} {}", jstr(e, &["message"]).unwrap_or_default()))
        });
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Yandex Music API answered {status}")));
    }
    Ok(v["result"].clone())
}

/// The player's signed MP3 link from a download-info answer (`host`, `path`, `ts`, `s`).
fn signed_mp3(host: &str, path: &str, ts: &str, s: &str, track_id: &str) -> String {
    use md5::{Digest, Md5};
    let key: String = Md5::digest(format!("XGRlBW9FXlekgbPrRHuSiA{}{s}", path.get(1..).unwrap_or("")).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("https://{host}/get-mp3/{key}/{ts}{path}?track-id={track_id}")
}

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    Regex::new(&format!(r"<{tag}>([^<]*)</{tag}>")).ok()?.captures(xml).map(|c| c[1].to_string())
}

fn artist_names(list: &Value) -> Option<String> {
    let names: Vec<String> = list
        .as_array()?
        .iter()
        .filter_map(|a| {
            let mut n = jstr(a, &["name"])?;
            for d in a["decomposed"].as_array().into_iter().flatten() {
                match d {
                    Value::String(s) => n.push_str(s),
                    Value::Object(_) => n.push_str(&jstr(d, &["name"]).unwrap_or_default()),
                    _ => {}
                }
            }
            Some(n)
        })
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Track { album, track } => track_media(http, &album, &track).await,
        Kind::Album(id) => {
            let a = api(http, &format!("/albums/{id}/with-tracks")).await?;
            let tracks: Vec<&Value> = a["volumes"].as_array().into_iter().flatten().flat_map(|v| v.as_array().into_iter().flatten()).collect();
            let mut title = jstr(&a, &["title"]).unwrap_or_else(|| id.clone());
            if let Some(ar) = jstr(&a, &["artists", "0", "name"]) {
                title = format!("{ar} - {title}");
            }
            if let Some(y) = ju64(&a, &["year"]) {
                title = format!("{title} ({y})");
            }
            Ok(list(&id, title, "yandexmusic:album", url, jstr(&a, &["artists", "0", "name"]), entries(tracks.into_iter())))
        }
        Kind::Playlist { user, id } => {
            let p = api(http, &format!("/users/{user}/playlists/{id}")).await?;
            let tracks: Vec<&Value> = p["tracks"].as_array().into_iter().flatten().map(|t| if t["track"].is_object() { &t["track"] } else { t }).collect();
            Ok(list(&id, jstr(&p, &["title"]).unwrap_or_else(|| id.clone()), "yandexmusic:playlist", url, jstr(&p, &["owner", "name"]).or(Some(user)), entries(tracks.into_iter())))
        }
        Kind::ArtistTracks(id) => {
            let info = api(http, &format!("/artists/{id}/brief-info")).await.unwrap_or_default();
            let name = jstr(&info, &["artist", "name"]);
            let mut all = Vec::new();
            for page in 0..50 {
                let r = api(http, &format!("/artists/{id}/tracks?page={page}&page-size=100")).await?;
                let tracks = r["tracks"].as_array().cloned().unwrap_or_default();
                all.extend(entries(tracks.iter()));
                let total = ju64(&r, &["pager", "total"]).unwrap_or(0) as usize;
                if tracks.is_empty() || all.len() >= total {
                    break;
                }
            }
            Ok(list(&id, format!("{} - Треки", name.clone().unwrap_or_else(|| id.clone())), "yandexmusic:artist:tracks", url, name, all))
        }
        Kind::ArtistAlbums(id) => {
            let info = api(http, &format!("/artists/{id}/brief-info")).await.unwrap_or_default();
            let name = jstr(&info, &["artist", "name"]);
            let r = api(http, &format!("/artists/{id}/direct-albums?page-size=1000&sort-by=year")).await?;
            let e = r["albums"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| {
                    let aid = a["id"].as_i64()?.to_string();
                    Some(Entry { url: format!("https://music.yandex.ru/album/{aid}"), id: Some(aid), title: jstr(a, &["title"]), ..Default::default() })
                })
                .collect();
            Ok(list(&id, format!("{} - Альбомы", name.clone().unwrap_or_else(|| id.clone())), "yandexmusic:artist:albums", url, name, e))
        }
    }
}

fn entries<'a>(tracks: impl Iterator<Item = &'a Value>) -> Vec<Entry> {
    tracks
        .filter_map(|t| {
            let tid = jstr(t, &["id"]).or_else(|| jstr(t, &["realId"]))?;
            let aid = jstr(t, &["albums", "0", "id"])?;
            Some(Entry {
                url: format!("https://music.yandex.ru/album/{aid}/track/{tid}"),
                id: Some(tid),
                title: jstr(t, &["title"]),
                duration: jnum(t, &["durationMs"]).map(|d| d / 1000.0),
                uploader: artist_names(&t["artists"]),
            })
        })
        .collect()
}

fn list(id: &str, title: String, ex: &str, url: &str, uploader: Option<String>, entries: Vec<Entry>) -> Extracted {
    Extracted::Playlist(Playlist { id: id.into(), title, extractor: ex.into(), webpage_url: url.into(), uploader, entries })
}

async fn track_media(http: &Http, album_id: &str, track_id: &str) -> Result<Extracted> {
    let r = api(http, &format!("/tracks/{track_id}:{album_id}")).await?;
    let t = if r.is_array() { r[0].clone() } else { r };
    let title = jstr(&t, &["title"]).ok_or_else(|| ExtractError::unavailable(format!("Yandex Music: track {track_id} not found")))?;
    let infos = api(http, &format!("/tracks/{track_id}:{album_id}/download-info")).await.map_err(|e| {
        if e.message.contains("no-rights") {
            ExtractError::login("Yandex Music: no rights to play this track here; pass --cookies of a signed-in session")
        } else {
            e
        }
    })?;
    let mut formats = Vec::new();
    for info in infos.as_array().into_iter().flatten() {
        let codec = jstr(info, &["codec"]).unwrap_or_else(|| "mp3".into());
        if codec != "mp3" || info["preview"].as_bool() == Some(true) {
            continue;
        }
        let Some(src) = jstr(info, &["downloadInfoUrl"]) else { continue };
        let Ok((_, xml)) = http.get_text(&src, &[]).await else { continue };
        let (Some(host), Some(path), Some(ts), Some(s)) = (xml_tag(&xml, "host"), xml_tag(&xml, "path"), xml_tag(&xml, "ts"), xml_tag(&xml, "s")) else {
            continue;
        };
        let abr = jnum(info, &["bitrateInKbps"]);
        let mut f = Format::http(&format!("mp3-{}", abr.unwrap_or(0.0) as u32), &signed_mp3(&host, &path, &ts, &s, track_id), "mp3").audio_only("mp3");
        f.abr = abr;
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::login("Yandex Music: no full-length stream for this track; pass --cookies of a signed-in (Plus) session"));
    }
    let artist = artist_names(&t["artists"]);
    let album = &t["albums"][0];
    let cover = jstr(album, &["coverUri"]).or_else(|| jstr(&t, &["coverUri"])).map(|c| {
        let c = c.replace("%%", "orig");
        if c.starts_with("http") { c } else { format!("https://{c}") }
    });
    Ok(Extracted::Video(Media {
        id: track_id.into(),
        title: match &artist {
            Some(a) => format!("{a} - {title}"),
            None => title,
        },
        extractor: "yandexmusic:track".into(),
        webpage_url: format!("https://music.yandex.ru/album/{album_id}/track/{track_id}"),
        uploader: artist,
        duration: jnum(&t, &["durationMs"]).map(|d| d / 1000.0),
        thumbnail: cover,
        playlist: jstr(album, &["title"]),
        playlist_index: ju64(album, &["trackPosition", "index"]).map(|i| i as usize),
        tags: jstr(album, &["genre"]).into_iter().collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("http://music.yandex.ru/album/540508/track/4878838"), Some(Kind::Track { album: "540508".into(), track: "4878838".into() }));
        assert_eq!(kind("http://music.yandex.com/album/540508/track/4878838"), Some(Kind::Track { album: "540508".into(), track: "4878838".into() }));
        assert_eq!(kind("https://music.yandex.ru/album/3840501"), Some(Kind::Album("3840501".into())));
        assert_eq!(kind("http://music.yandex.ru/users/music.partners/playlists/1245"), Some(Kind::Playlist { user: "music.partners".into(), id: "1245".into() }));
        assert_eq!(kind("https://music.yandex.ru/artist/617526/tracks"), Some(Kind::ArtistTracks("617526".into())));
        assert_eq!(kind("https://music.yandex.ru/artist/617526/albums"), Some(Kind::ArtistAlbums("617526".into())));
        assert_eq!(kind("https://music.yandex.ru/artist/617526"), None);
    }

    #[test]
    fn signing() {
        // md5("XGRlBW9FXlekgbPrRHuSiA" + "a/b" + "s1")
        let u = signed_mp3("h.example", "/a/b", "ts0", "s1", "7");
        assert_eq!(u, "https://h.example/get-mp3/cacbbbc9bbc6639b7a5f906431b7791b/ts0/a/b?track-id=7");
    }

    #[test]
    fn xml() {
        let x = "<download-info><host>s.example</host><path>/p/x</path><ts>0005</ts><region>-1</region><s>abc</s></download-info>";
        assert_eq!(xml_tag(x, "host").as_deref(), Some("s.example"));
        assert_eq!(xml_tag(x, "s").as_deref(), Some("abc"));
    }
}
