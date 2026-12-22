//! Jamendo tracks (`jamendo.com/track/<id>`) and albums (`jamendo.com/album/<id>`) through the web app's API
//! (`www.jamendo.com/api/...`, which wants the app's `X-Jam-Call` request header, as in yt-dlp). A track comes as
//! MP3 (96 kbit/s and VBR) and Ogg Vorbis.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;
use sha1::{Digest, Sha1};

pub fn matches(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    // licensing.jamendo.com/<lang>/track/<id>
    let p: Vec<&str> = p.iter().map(String::as_str).skip_while(|s| s.len() == 2 && h == "licensing.jamendo.com").collect();
    (h == "jamendo.com" || h == "licensing.jamendo.com") && p.len() >= 2 && matches!(p[0], "track" | "album") && p[1].chars().all(|c| c.is_ascii_digit())
}

fn kind_and_id(url: &str) -> Option<(String, String)> {
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "track" || s == "album")?;
    Some((p[i].clone(), p.get(i + 1)?.clone()))
}

async fn api(http: &Http, resource: &str, id: &str) -> Result<Value> {
    let path = format!("/api/{resource}s");
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let rand = format!("0.{nanos:09}");
    let digest = Sha1::digest(format!("{path}{rand}").as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let call = format!("${hex}*{rand}~");
    let d = http.get_json(&format!("https://www.jamendo.com{path}?id%5B%5D={id}"), &[("X-Jam-Call", &call)]).await?;
    d.as_array().and_then(|a| a.first()).cloned().ok_or_else(|| ExtractError::unavailable(format!("Jamendo: {resource} {id} not found")))
}

fn thumbs(d: &Value) -> Vec<Thumbnail> {
    let mut out: Vec<Thumbnail> = Vec::new();
    for group in d["cover"].as_object().into_iter().flat_map(|o| o.values()) {
        for (k, u) in group.as_object().into_iter().flatten() {
            let Some(u) = u.as_str() else { continue };
            if out.iter().any(|t| t.url == u) {
                continue;
            }
            let w = k.trim_start_matches("size").parse().ok();
            out.push(Thumbnail { url: u.to_string(), width: w, height: w });
        }
    }
    out.sort_by_key(|t| t.width.unwrap_or(0));
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = kind_and_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == "album" {
        let a = api(http, "album", &id).await?;
        let artist = match jstr(&a, &["artistId"]) {
            Some(aid) => api(http, "artist", &aid).await.ok().and_then(|x| jstr(&x, &["name"])),
            None => None,
        };
        let entries = a["tracks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| jstr(t, &["id"]))
            .map(|tid| Entry { url: format!("https://www.jamendo.com/track/{tid}"), id: Some(tid), ..Default::default() })
            .collect();
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: jstr(&a, &["name"]).unwrap_or(id),
            extractor: "jamendo:album".into(),
            webpage_url: url.to_string(),
            uploader: artist,
            entries,
        }));
    }
    let t = api(http, "track", &id).await?;
    if t["status"]["available"].as_bool() == Some(false) {
        return Err(ExtractError::unavailable("Jamendo: this track is not available"));
    }
    let mut formats = Vec::new();
    for (key, codec, ext, abr, pref) in [("mp31", "mp3", "mp3", Some(96.0), 0), ("mp3", "mp3", "mp3", Some(96.0), 0), ("mp32", "mp3", "mp3", None, 2), ("ogg", "vorbis", "ogg", None, 1)] {
        let Some(u) = jstr(&t, &["stream", key]) else { continue };
        if formats.iter().any(|f: &Format| f.url == u || (key == "mp3" && f.format_id == "mp31")) {
            continue;
        }
        let id = if key == "mp3" { "mp31" } else { key };
        let mut f = Format::http(id, &u, ext).audio_only(codec);
        f.abr = abr;
        f.preference = Some(pref);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Jamendo gave no stream for this track"));
    }
    let artist = match jstr(&t, &["artistId"]) {
        Some(aid) => api(http, "artist", &aid).await.ok().and_then(|x| jstr(&x, &["name"])),
        None => None,
    };
    let ts = jnum(&t, &["dateReleased"]).or_else(|| jnum(&t, &["dateCreated"])).map(|x| x as i64);
    let thumbs = thumbs(&t);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&t, &["name"]).unwrap_or(id),
        extractor: "jamendo".into(),
        webpage_url: url.to_string(),
        uploader: artist,
        uploader_id: jstr(&t, &["artistId"]),
        duration: jnum(&t, &["duration"]),
        description: jstr(&t, &["description"]).filter(|d| !d.is_empty()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: ju64(&t, &["stats", "listenedAll"]),
        like_count: ju64(&t, &["stats", "favorited"]),
        tags: t["tags"].as_array().map(|a| a.iter().filter_map(|x| jstr(x, &["name"])).collect()).unwrap_or_default(),
        thumbnail: thumbs.last().map(|x| x.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert!(super::matches("https://www.jamendo.com/track/196219/stories-from-emona-i"));
        assert!(super::matches("https://licensing.jamendo.com/en/track/1496667/energetic-rock"));
        assert!(super::matches("https://www.jamendo.com/album/29279/between-two-worlds"));
        assert!(!super::matches("https://www.jamendo.com/start"));
        assert_eq!(super::kind_and_id("https://licensing.jamendo.com/en/track/1496667/x"), Some(("track".into(), "1496667".into())));
    }
}
