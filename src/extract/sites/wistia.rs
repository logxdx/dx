//! Wistia (`fast.wistia.net/embed/iframe/<id>`, `.../embed/medias/<id>.json`, `<account>.wistia.com/medias/<id>`)
//! through the embed's media JSON: every transcoded MP4, the original upload, and captions. Pages that embed a Wistia
//! player (`wistia_async_<id>`) are sent here by the generic extractor. Playlists (`.../embed/playlists/<id>`) and
//! channels (`.../embed/channel/<id>`) are playlists of their medias.

use crate::extract::util::{host, jnum, jstr, ju64, path_parts, unsmuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    media_id(url).is_some() || list_id(url).is_some()
}

/// The id after the first of `kinds` in a Wistia link's path (`[embed/]<kind>/<id>`), with that kind.
fn id_after(url: &str, kinds: &[&str]) -> Option<(String, String)> {
    let h = host(url);
    if !(h.ends_with("wistia.net") || h.ends_with("wistia.com") || h == "wi.st" || h.ends_with(".wi.st")) {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| kinds.contains(&s.as_str()))?;
    if p[..i].iter().any(|s| s != "embed") {
        return None;
    }
    let id = p.get(i + 1)?.trim_end_matches(".json").trim_end_matches(".jsonp").to_string();
    (id.len() == 10 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())).then(|| (p[i].clone(), id))
}

fn media_id(url: &str) -> Option<String> {
    id_after(url, &["iframe", "medias"]).map(|(_, id)| id)
}

/// (`playlists` | `channel`, id): yt-dlp's WistiaPlaylist and WistiaChannel.
fn list_id(url: &str) -> Option<(String, String)> {
    id_after(url, &["playlists", "channel"])
}

/// The medias of a playlist's embed JSON, as (hashed id, name).
fn playlist_medias(d: &Value) -> Vec<(String, Option<String>)> {
    d.get(0)
        .and_then(|p| p["medias"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let c = &m["embed_config"]["media"];
            Some((jstr(c, &["hashedId"])?, jstr(c, &["name"]).or_else(|| jstr(m, &["name"]))))
        })
        .collect()
}

/// The first series of a channel: (title, every video or episode as (hashed id, name)).
fn channel_videos(d: &Value) -> (Option<String>, Vec<(String, Option<String>)>) {
    let series = &d["series"][0];
    let mut out = Vec::new();
    for s in series["sections"].as_array().into_iter().flatten() {
        for v in ["videos", "episodes"].iter().filter_map(|k| s[*k].as_array()).flatten() {
            if let Some(id) = jstr(v, &["hashedId"]) {
                out.push((id, jstr(v, &["name"])));
            }
        }
    }
    (jstr(series, &["title"]), out)
}

/// A channel's data from its page, for channels whose JSON API refuses: `wchanneljsonp-<id>'] = "<base64 of the
/// url-encoded JSON>"`.
async fn channel_from_page(http: &Http, id: &str) -> Result<Value> {
    let (_, html) = http
        .get_text(&format!("https://fast.wistia.net/embed/channel/{id}"), &[])
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::unavailable("Wistia: this channel is unavailable") } else { e })?;
    let re = regex::Regex::new(&format!(r#"wchanneljsonp-{id}'\]\s*=[^"]*"([A-Za-z0-9=/+]*)""#)).map_err(|e| ExtractError::parse(e.to_string()))?;
    let b64 = re.captures(&html).map(|c| c[1].to_string()).ok_or_else(|| ExtractError::unavailable("Wistia: this channel is unavailable"))?;
    let raw = crate::extract::util::base64_decode(&b64).ok_or_else(|| ExtractError::parse("Wistia: bad channel data"))?;
    let text = url::form_urlencoded::parse(format!("x={}", String::from_utf8_lossy(&raw)).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("Wistia: channel data is not JSON ({e})")))
}

async fn list(http: &Http, url: &str, embedder: Option<String>, kind: &str, id: &str) -> Result<Extracted> {
    let base = format!("https://fast.wistia.net/embed/{kind}/{id}");
    let referer = embedder.unwrap_or_else(|| url.to_string());
    let (title, items, extractor) = if kind == "playlists" {
        let d = http.get_json(&format!("{base}.json"), &[("Referer", &referer)]).await?;
        if let Some(e) = d.get("error").filter(|e| !e.is_null() && e.as_bool() != Some(false)) {
            return Err(ExtractError::unavailable(format!("Wistia: {}", e.as_str().unwrap_or("playlist unavailable"))));
        }
        (None, playlist_medias(&d), "wistia:playlist")
    } else {
        // Some channels answer the JSON API with 403; their page may still carry the data.
        let d = match http.get_json_status(&format!("{base}.json"), &[("Referer", &referer)]).await {
            Ok((200, d)) if d.get("error").is_none() => d,
            _ => channel_from_page(http, id).await?,
        };
        let (title, items) = channel_videos(&d);
        (title, items, "wistia:channel")
    };
    let entries = items
        .into_iter()
        .map(|(mid, name)| Entry { url: format!("https://fast.wistia.net/embed/iframe/{mid}"), id: Some(mid), title: name, ..Default::default() })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: extractor.into(),
        webpage_url: base,
        entries,
        ..Default::default()
    }))
}

/// The formats, thumbnails and captions in a media JSON's `media` object.
fn parse(media: &Value) -> (Vec<Format>, Vec<Thumbnail>, BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    let mut thumbs = Vec::new();
    for a in media["assets"].as_array().into_iter().flatten() {
        let Some(u) = jstr(a, &["url"]) else { continue };
        let t = jstr(a, &["type"]).unwrap_or_default();
        if a.get("status").and_then(Value::as_i64).is_some_and(|s| s != 2) || t == "preview" || t == "storyboard" {
            continue;
        }
        let (w, h) = (ju64(a, &["width"]).map(|x| x as u32), ju64(a, &["height"]).map(|x| x as u32));
        if t == "still" || t == "still_image" {
            thumbs.push(Thumbnail { url: u.replace(".bin", ".jpg"), width: w, height: h });
            continue;
        }
        let ext = jstr(a, &["ext"]).or_else(|| jstr(a, &["container"])).unwrap_or_else(|| "mp4".into());
        if ext == "m3u8" || t.starts_with("hls") {
            continue; // The same renditions are there as MP4 files.
        }
        let display = jstr(a, &["display_name"]).unwrap_or_default();
        let id = match t.strip_suffix("_video") {
            Some(base) if !display.is_empty() => format!("{base}-{display}"),
            _ => t.clone(),
        };
        let ext = if ext == "mov" { "mp4".to_string() } else { ext };
        let mut f = Format::http(&id, &u, &ext);
        f.tbr = jnum(a, &["bitrate"]).filter(|b| *b > 0.0);
        f.filesize = ju64(a, &["size"]).filter(|s| *s > 0);
        if display == "Audio" {
            f = f.audio_only("mp4a.40.2");
        } else {
            f.width = w;
            f.height = h;
            f.vcodec = jstr(a, &["codec"]);
        }
        if t == "original" {
            f.preference = Some(1);
        }
        formats.push(f);
    }
    let id = jstr(media, &["hashedId"]).unwrap_or_default();
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in media["captions"].as_array().into_iter().flatten() {
        let Some(lang) = jstr(c, &["language"]) else { continue };
        let url = format!("https://fast.wistia.net/embed/captions/{id}.vtt?language={lang}");
        subs.entry(lang).or_default().push(Subtitle { url, ext: "vtt".into(), name: jstr(c, &["english_name"]) });
    }
    thumbs.sort_by_key(|t| t.width.unwrap_or(0));
    (formats, thumbs, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    if let Some((kind, id)) = list_id(&url) {
        return list(http, &url, embedder, &kind, &id).await;
    }
    let id = media_id(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let api = format!("https://fast.wistia.net/embed/medias/{id}.json");
    let referer = embedder.unwrap_or_else(|| format!("https://fast.wistia.net/embed/iframe/{id}"));
    let d = http.get_json(&api, &[("Referer", &referer)]).await?;
    if d.get("error").is_some_and(|e| e.as_bool() != Some(false)) {
        return Err(ExtractError::unavailable("Wistia: media not found, private, or limited to the site that embeds it"));
    }
    let media = &d["media"];
    let protected = ["embed_options", "embedOptions"]
        .iter()
        .any(|k| jstr(media, &[k, "plugin", "passwordProtectedVideo", "on"]).as_deref() == Some("true"));
    if protected {
        return Err(ExtractError::login("Wistia: this video is password-protected"));
    }
    let (formats, thumbnails, subtitles) = parse(media);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Wistia has no playable file for this media"));
    }
    let ts = jnum(media, &["createdAt"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(media, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "wistia".into(),
        webpage_url: format!("https://fast.wistia.net/embed/iframe/{id}"),
        description: jstr(media, &["seoDescription"]),
        duration: jnum(media, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        view_count: ju64(media, &["stats", "pageLoadCount"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_assets() {
        assert_eq!(media_id("https://fast.wistia.net/embed/iframe/lerfe4f796?videoFoam=true").as_deref(), Some("lerfe4f796"));
        assert_eq!(media_id("http://fast.wistia.com/embed/medias/sh7fpupwlt.json").as_deref(), Some("sh7fpupwlt"));
        assert_eq!(media_id("https://acme.wistia.com/medias/sh7fpupwlt").as_deref(), Some("sh7fpupwlt"));
        assert_eq!(media_id("https://wistia.com/learn/marketing"), None);
        assert_eq!(list_id("https://fast.wistia.net/embed/playlists/aodt9etokc"), Some(("playlists".into(), "aodt9etokc".into())));
        assert_eq!(
            list_id("https://fast.wistia.net/embed/channel/3802iirk0l?wchannelid=3802iirk0l&wmediaid=sp5dqjzw3n"),
            Some(("channel".into(), "3802iirk0l".into()))
        );
        assert_eq!(media_id("https://fast.wistia.net/embed/channel/3802iirk0l"), None);
        assert_eq!(list_id("https://fast.wistia.net/embed/iframe/lerfe4f796"), None);
        let pl = json!([{"medias":[{"name":"A","embed_config":{"media":{"hashedId":"abcdefghij","name":"Media A"}}},{"name":"B"}]}]);
        assert_eq!(playlist_medias(&pl), vec![("abcdefghij".to_string(), Some("Media A".to_string()))]);
        let ch = json!({"series":[{"title":"S","sections":[{"videos":[{"hashedId":"v1","name":"One"}]},{"episodes":[{"hashedId":"e1"}]}]}]});
        let (t, v) = channel_videos(&ch);
        assert_eq!((t.as_deref(), v.len(), v[1].0.as_str()), (Some("S"), 2, "e1"));
        let m = json!({"hashedId":"lerfe4f796","assets":[
            {"type":"original","url":"https://e/d/0.bin","width":1884,"height":1060,"size":17304344,"bitrate":11963,"status":2},
            {"type":"hd_mp4_video","display_name":"720p","ext":"mp4","container":"mp4","codec":"h264","url":"https://e/d/1.bin","width":1280,"height":720},
            {"type":"storyboard","url":"https://e/d/2.bin"},
            {"type":"still_image","url":"https://e/d/3.bin","width":1884}],
            "captions":[{"language":"eng","english_name":"English"}]});
        let (f, t, s) = parse(&m);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "hd_mp4-720p");
        assert_eq!((f[1].url.as_str(), f[1].ext.as_str()), ("https://e/d/1.bin", "mp4"));
        assert_eq!(f[0].preference, Some(1));
        assert_eq!(t[0].url, "https://e/d/3.jpg");
        assert!(s["eng"][0].url.ends_with("lerfe4f796.vtt?language=eng"));
    }
}
