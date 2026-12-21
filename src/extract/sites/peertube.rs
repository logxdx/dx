//! PeerTube, on any instance: videos (`/videos/watch/<uuid>`, `/w/<short-uuid>`, `/videos/embed/<id>`) and
//! playlists (`/w/p/<id>`, `/videos/watch/playlist/<id>`), through the instance's REST API (`/api/v1/videos/<id>`):
//! the MP4 files of every resolution, the HLS master, captions. A look-alike link on a site that is not PeerTube
//! falls back to the generic extractor.

use crate::extract::util::{date_from_unix, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

/// The error code for "this host is not a PeerTube instance": the router then tries the generic extractor.
pub const NOT_PEERTUBE: &str = "NOT_PEERTUBE";

#[derive(Debug, PartialEq)]
enum Target {
    Video(String),
    Playlist(String),
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    s.len() == 36 && [8, 13, 18, 23].iter().all(|&i| b[i] == b'-') && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// A short UUID: 22 base58 characters (no 0, O, I or l).
fn is_short(s: &str) -> bool {
    (20..=22).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() && !"0OIl".contains(c))
}

fn target(url: &str) -> Option<Target> {
    if !url.starts_with("http") {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let id_ok = |s: &str| is_uuid(s) || is_short(s);
    match p.as_slice() {
        ["w", "p", id] | ["videos", "watch", "playlist", id] | ["video-playlists", "embed", id] if id_ok(id) => Some(Target::Playlist(id.to_string())),
        ["w", id] | ["videos", "watch", id] | ["videos", "embed", id] if id_ok(id) => Some(Target::Video(id.to_string())),
        _ => None,
    }
}

fn base(url: &str) -> Option<String> {
    crate::extract::util::origin(url).map(|o| {
        let port = url::Url::parse(url).ok().and_then(|u| u.port()).map(|p| format!(":{p}")).unwrap_or_default();
        format!("{o}{port}")
    })
}

/// A video object from `/api/v1/videos/<id>` as formats.
fn formats_from(v: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    let mut add_files = |files: &Value, kind: &str| {
        for f in files.as_array().into_iter().flatten() {
            let Some(u) = jstr(f, &["fileUrl"]).or_else(|| jstr(f, &["fileDownloadUrl"])) else { continue };
            let res = ju64(f, &["resolution", "id"]).unwrap_or(0);
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
            let mut fm = Format::http(&format!("{kind}-{res}p"), &u, &ext);
            fm.filesize = ju64(f, &["size"]);
            fm.fps = jnum(f, &["fps"]).filter(|x| *x > 0.0);
            fm.height = ju64(f, &["height"]).or((res > 0).then_some(res)).map(|x| x as u32);
            fm.width = ju64(f, &["width"]).map(|x| x as u32);
            let has_video = f.get("hasVideo").and_then(Value::as_bool).unwrap_or(res > 0);
            let has_audio = f.get("hasAudio").and_then(Value::as_bool).unwrap_or(true);
            if !has_video {
                fm = fm.audio_only("mp4a.40.2");
                fm.ext = if ext == "mp4" { "m4a".into() } else { ext };
            } else if !has_audio {
                fm.acodec = Some("none".into());
            }
            out.push(fm);
        }
    };
    add_files(&v["files"], "web");
    for pl in v["streamingPlaylists"].as_array().into_iter().flatten() {
        add_files(&pl["files"], "hls-file");
    }
    for pl in v["streamingPlaylists"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(pl, &["playlistUrl"]) {
            let mut f = Format::hls("hls", &u);
            f.preference = Some(-1); // The same renditions as the files above, in segments.
            out.push(f);
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let t = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let base = base(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let not_pt = |_: ExtractError| ExtractError::new(NOT_PEERTUBE, format!("{base} is not a PeerTube instance"));
    match t {
        Target::Playlist(id) => {
            let info = http.get_json(&format!("{base}/api/v1/video-playlists/{id}"), &[]).await.map_err(not_pt)?;
            let mut entries = Vec::new();
            let mut start = 0;
            loop {
                let page = http.get_json(&format!("{base}/api/v1/video-playlists/{id}/videos?start={start}&count=100"), &[]).await?;
                let data = page["data"].as_array().cloned().unwrap_or_default();
                for item in &data {
                    let v = &item["video"];
                    let Some(uuid) = jstr(v, &["uuid"]) else { continue };
                    entries.push(Entry {
                        url: format!("{base}/videos/watch/{uuid}"),
                        id: Some(uuid),
                        title: jstr(v, &["name"]),
                        duration: jnum(v, &["duration"]),
                        uploader: jstr(v, &["account", "displayName"]),
                    });
                }
                start += 100;
                if data.is_empty() || start as u64 >= ju64(&page, &["total"]).unwrap_or(0) || start >= 5000 {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&info, &["uuid"]).unwrap_or(id.clone()),
                title: jstr(&info, &["displayName"]).unwrap_or(id),
                extractor: "peertube:playlist".into(),
                webpage_url: url.to_string(),
                uploader: jstr(&info, &["ownerAccount", "displayName"]),
                entries,
            }))
        }
        Target::Video(id) => {
            let (status, v) = http.get_json_status(&format!("{base}/api/v1/videos/{id}"), &[]).await.map_err(not_pt)?;
            if status >= 400 {
                if v.get("status").is_some() || v.get("detail").is_some() || v.get("error").is_some() {
                    let msg = jstr(&v, &["detail"]).or_else(|| jstr(&v, &["error"])).unwrap_or_else(|| format!("answered {status}"));
                    return Err(if status == 401 || status == 403 {
                        ExtractError::login(format!("PeerTube: {msg}"))
                    } else {
                        ExtractError::unavailable(format!("PeerTube: {msg}"))
                    });
                }
                return Err(not_pt(ExtractError::unsupported(url)));
            }
            if v.get("uuid").is_none() {
                return Err(not_pt(ExtractError::unsupported(url)));
            }
            let formats = formats_from(&v);
            if formats.is_empty() {
                return Err(ExtractError::unavailable("PeerTube has no playable file for this video (still transcoding?)"));
            }
            let uuid = jstr(&v, &["uuid"]).unwrap_or(id);
            let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
            if let Ok(caps) = http.get_json(&format!("{base}/api/v1/videos/{uuid}/captions"), &[]).await {
                for c in caps["data"].as_array().into_iter().flatten() {
                    let Some(u) = jstr(c, &["fileUrl"]).or_else(|| jstr(c, &["captionPath"]).map(|p| format!("{base}{p}"))) else { continue };
                    let lang = jstr(c, &["language", "id"]).unwrap_or_else(|| "und".into());
                    subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(c, &["language", "label"]) });
                }
            }
            let thumbs: Vec<Thumbnail> = ["thumbnailPath", "previewPath"]
                .iter()
                .filter_map(|k| jstr(&v, &[k]))
                .map(|p| Thumbnail { url: format!("{base}{p}"), width: None, height: None })
                .collect();
            let ts = jstr(&v, &["originallyPublishedAt"]).or_else(|| jstr(&v, &["publishedAt"])).and_then(|t| unix_from_iso(&t));
            Ok(Extracted::Video(Media {
                id: uuid.clone(),
                title: jstr(&v, &["name"]).unwrap_or_else(|| uuid.clone()),
                extractor: "peertube".into(),
                webpage_url: jstr(&v, &["url"]).unwrap_or_else(|| format!("{base}/videos/watch/{uuid}")),
                description: jstr(&v, &["description"]),
                uploader: jstr(&v, &["account", "displayName"]),
                uploader_id: jstr(&v, &["account", "name"]).map(|n| format!("{n}@{}", jstr(&v, &["account", "host"]).unwrap_or_default())),
                channel: jstr(&v, &["channel", "displayName"]),
                channel_id: jstr(&v, &["channel", "name"]),
                duration: jnum(&v, &["duration"]).filter(|d| *d > 0.0),
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                view_count: ju64(&v, &["views"]),
                like_count: ju64(&v, &["likes"]),
                tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                age_limit: v.get("nsfw").and_then(Value::as_bool).map(|n| if n { 18 } else { 0 }),
                is_live: v.get("isLive").and_then(Value::as_bool),
                thumbnail: thumbs.last().map(|t| t.url.clone()),
                thumbnails: thumbs,
                formats,
                subtitles,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_files() {
        let v = |s: &str| Some(Target::Video(s.into()));
        assert_eq!(target("https://framatube.org/videos/watch/9c9de5e8-0a1e-484a-b099-e80766180a6d"), v("9c9de5e8-0a1e-484a-b099-e80766180a6d"));
        assert_eq!(target("https://framatube.org/w/kkGMgK9ZtnKfYAgnEtQxbv"), v("kkGMgK9ZtnKfYAgnEtQxbv"));
        assert_eq!(target("https://tube.example/videos/embed/9c9de5e8-0a1e-484a-b099-e80766180a6d?start=3"), v("9c9de5e8-0a1e-484a-b099-e80766180a6d"));
        assert_eq!(target("https://framatube.org/w/p/8kYZRwvCa23DG6MG5qbArG"), Some(Target::Playlist("8kYZRwvCa23DG6MG5qbArG".into())));
        assert_eq!(target("https://example.com/w/about"), None);
        assert_eq!(target("https://example.com/videos/watch/latest"), None);
        let j = serde_json::json!({"files":[],"streamingPlaylists":[{"playlistUrl":"https://t/m.m3u8","files":[
            {"resolution":{"id":720},"width":1280,"height":720,"size":10,"fps":24,"fileUrl":"https://t/a-720-fragmented.mp4","hasAudio":false,"hasVideo":true},
            {"resolution":{"id":0},"size":2,"fileUrl":"https://t/a-0-fragmented.mp4","hasAudio":true,"hasVideo":false}]}]});
        let f = formats_from(&j);
        assert_eq!(f.len(), 3);
        assert!(f[0].is_video_only() && f[0].height == Some(720));
        assert!(f[1].is_audio_only() && f[1].ext == "m4a");
        assert_eq!(f[2].format_id, "hls");
    }
}
