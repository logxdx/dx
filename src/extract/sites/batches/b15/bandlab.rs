//! BandLab: songs, tracks and video posts (`bandlab.com/track/<id>`, `/post/<id>`, `/revision/<id>`,
//! `/embed/?id=<id>`) and albums and collections as lists (`bandlab.com/[<user>/]albums/<id>`, `.../collections/<id>`,
//! `/embed/collection/?id=<id>`), through the web app's v1.3 API. Songs are the mixdown (M4A); tracks a sample.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, query_param, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    /// The URL type (`track`, `post`, `revision`, `embed`) and the id.
    Item(String, String),
    /// `albums`, `collections` or `embed`, and the id.
    List(String, String),
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn is_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit() || c == '_' || c == '-')
}

fn kind(url: &str) -> Option<Kind> {
    if host(url) != "bandlab.com" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        [t @ ("track" | "post" | "revision"), id] if is_id(id) => Some(Kind::Item(t.to_string(), id.to_string())),
        ["embed"] => query_param(url, "id").filter(|i| is_id(i)).map(|i| Kind::Item("embed".into(), i)),
        ["embed", "collection"] => query_param(url, "id").filter(|i| is_id(i)).map(|i| Kind::List("embed".into(), i)),
        [t @ ("albums" | "collections"), id] | [_, t @ ("albums" | "collections"), id] if is_id(id) => {
            Some(Kind::List(t.to_string(), id.to_string()))
        }
        _ => None,
    }
}

async fn call(http: &Http, endpoint: &str, id: &str, query: &str) -> Result<(u16, Value)> {
    let u = format!("https://www.bandlab.com/api/v1.3/{endpoint}/{id}{query}");
    http.get_json_status(
        &u,
        &[
            ("Accept", "application/json"),
            ("Referer", "https://www.bandlab.com/"),
            ("x-client-id", "BandLab-Web"),
            ("x-client-version", "10.1.124"),
        ],
    )
    .await
}

fn api_err(status: u16, v: &Value) -> ExtractError {
    let code = jstr(v, &["errorCode"]).unwrap_or_else(|| status.to_string());
    match status {
        401 | 403 => ExtractError::login(format!("BandLab: this is private ({code}); a share link with its sharedKey, or --cookies, may open it")),
        404 => ExtractError::unavailable(format!("BandLab: not found ({code})")),
        _ => ExtractError::new("HTTP_STATUS", format!("BandLab API answered {status} ({code})")),
    }
}

fn audio(id: &str, url: &str) -> Format {
    let ext = url_ext(url).filter(|e| e.len() <= 4).unwrap_or_else(|| "m4a".into());
    let codec = if ext == "mp3" { "mp3" } else { "aac" };
    Format::http(id, url, &ext).audio_only(codec)
}

fn media_base(id: String, title: Option<String>, page: String, d: &Value) -> Media {
    let ts = jstr(d, &["createdOn"]).and_then(|t| unix_from_iso(&t));
    Media {
        title: title.unwrap_or_else(|| id.clone()),
        id,
        extractor: "Bandlab".into(),
        webpage_url: page,
        uploader: jstr(d, &["creator", "name"]),
        uploader_id: jstr(d, &["creator", "username"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: ju64(d, &["counters", "likes"]),
        view_count: ju64(d, &["counters", "plays"]),
        ..Default::default()
    }
}

fn parse_revision(r: &Value, page: Option<&str>) -> Result<Media> {
    let id = jstr(r, &["revisionId"]).or_else(|| jstr(r, &["id"])).unwrap_or_default();
    let file = jstr(r, &["mixdown", "file"]).ok_or_else(|| ExtractError::unavailable("BandLab: this song has no mixdown to play"))?;
    let page = page.map(str::to_string).unwrap_or_else(|| format!("https://www.bandlab.com/revision/{id}"));
    let mut m = media_base(id, jstr(r, &["song", "name"]), page, r);
    m.description = jstr(r, &["description"]).filter(|d| !d.is_empty());
    m.thumbnail = jstr(r, &["song", "picture", "url"]);
    m.duration = jnum(r, &["mixdown", "duration"]);
    m.tags = r["genres"].as_array().into_iter().flatten().filter_map(|g| jstr(g, &["name"])).collect();
    m.formats = vec![audio("mixdown", &file)];
    Ok(m)
}

fn parse_track(t: &Value, page: Option<&str>) -> Result<Media> {
    let id = jstr(t, &["revisionId"]).or_else(|| jstr(t, &["id"])).unwrap_or_default();
    let file = jstr(t, &["track", "sample", "audioUrl"]).ok_or_else(|| ExtractError::unavailable("BandLab: this track has no audio"))?;
    let page = page.map(str::to_string).unwrap_or_else(|| format!("https://www.bandlab.com/post/{}", jstr(t, &["id"]).unwrap_or_default()));
    let mut m = media_base(id, jstr(t, &["track", "name"]), page, t);
    m.description = jstr(t, &["caption"]).filter(|d| !d.is_empty());
    m.thumbnail = jstr(t, &["track", "picture", "original"]).or_else(|| jstr(t, &["track", "picture", "url"]));
    m.duration = jnum(t, &["track", "sample", "duration"]);
    m.formats = vec![audio("sample", &file)];
    Ok(m)
}

fn parse_video(v: &Value, page: Option<&str>) -> Result<Media> {
    let id = jstr(v, &["id"]).unwrap_or_default();
    let file = jstr(v, &["video", "url"]).ok_or_else(|| ExtractError::unavailable("BandLab: this video post has no video"))?;
    let caption = jstr(v, &["caption"]).unwrap_or_default();
    let mut title: String = caption.replace('\n', " ");
    if title.chars().count() > 72 {
        title = title.chars().take(69).collect::<String>() + "...";
    }
    let page = page.map(str::to_string).unwrap_or_else(|| format!("https://www.bandlab.com/post/{id}"));
    let mut m = media_base(id, Some(title).filter(|t| !t.is_empty()), page, v);
    m.description = Some(caption).filter(|d| !d.is_empty());
    m.thumbnail = jstr(v, &["video", "picture", "url"]);
    m.duration = jnum(v, &["video", "duration"]);
    m.view_count = ju64(v, &["video", "counters", "plays"]).or(m.view_count);
    m.like_count = ju64(v, &["video", "counters", "likes"]).or(m.like_count);
    let ext = url_ext(&file).filter(|e| e.len() <= 4).unwrap_or_else(|| "mp4".into());
    m.formats = vec![if ext == "m3u8" { Format::hls("hls", &file) } else { Format::http("video", &file, &ext) }];
    Ok(m)
}

async fn item(http: &Http, url: &str, url_type: &str, display_id: &str) -> Result<Media> {
    let mut revision_id = query_param(url, "revId").or_else(|| query_param(url, "id"));
    if url_type == "revision" {
        revision_id = Some(display_id.to_string());
    }
    let page = Some(url.split('#').next().unwrap_or(url));
    let mut revision = Value::Null;
    if revision_id.is_none() {
        let q = query_param(url, "sharedKey").map(|k| format!("?sharedKey={}", crate::extract::util::enc(&k))).unwrap_or_default();
        let (st, post) = call(http, "posts", display_id, &q).await?;
        if st >= 400 || post.get("errorCode").is_some_and(|c| !c.is_null()) {
            return Err(api_err(st.max(400), &post));
        }
        revision_id = jstr(&post, &["revisionId"]).or_else(|| jstr(&post, &["revision", "id"]));
        revision = post["revision"].clone();
        if !revision.is_object() && revision_id.is_none() {
            return match jstr(&post, &["type"]).as_deref() {
                Some("Video") => parse_video(&post, page),
                Some("Track") => parse_track(&post, page),
                t => Err(ExtractError::unavailable(format!("BandLab: can't play a post of type {}", t.unwrap_or("unknown")))),
            };
        }
    }
    if !revision.is_object() {
        let rid = revision_id.unwrap_or_default();
        let (st, r) = call(http, "revisions", &rid, "?edit=false").await?;
        if st >= 400 {
            return Err(api_err(st, &r));
        }
        revision = r;
    }
    parse_revision(&revision, page)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Item(t, id) => item(http, url, &t, &id).await.map(Extracted::Video),
        Kind::List(t, id) => {
            let endpoints: &[&str] = match t.as_str() {
                "albums" => &["albums"],
                "collections" => &["collections"],
                _ => &["collections", "albums"],
            };
            let mut data = Value::Null;
            let mut last = (404, Value::Null);
            for ep in endpoints {
                let (st, v) = call(http, ep, &id, "").await?;
                if st < 400 && v.get("errorCode").is_none_or(Value::is_null) {
                    data = v;
                    break;
                }
                last = (st, v);
            }
            if data.is_null() {
                return Err(api_err(last.0.max(400), &last.1));
            }
            let entries = data["posts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    let ty = jstr(p, &["type"])?;
                    let (url, title) = match ty.as_str() {
                        "Revision" => {
                            let rid = jstr(p, &["revision", "id"]).or_else(|| jstr(p, &["revisionId"]))?;
                            (format!("https://www.bandlab.com/revision/{rid}"), jstr(p, &["revision", "song", "name"]))
                        }
                        "Track" | "Video" => {
                            let pid = jstr(p, &["id"])?;
                            let title = if ty == "Track" { jstr(p, &["track", "name"]) } else { jstr(p, &["caption"]) };
                            (format!("https://www.bandlab.com/post/{pid}"), title)
                        }
                        _ => return None,
                    };
                    Some(Entry { url, title, id: jstr(p, &["revisionId"]).or_else(|| jstr(p, &["id"])), duration: None, uploader: jstr(p, &["creator", "name"]) })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: id.clone(),
                title: jstr(&data, &["name"]).unwrap_or(id),
                extractor: "BandlabPlaylist".into(),
                webpage_url: url.to_string(),
                uploader: jstr(&data, &["creator", "name"]),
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
        let item = |t: &str, i: &str| Some(Kind::Item(t.into(), i.into()));
        assert_eq!(
            kind("https://www.bandlab.com/track/04b37e88dba24967b9dac8eb8567ff39_07d7f906fc96ee11b75e000d3a428fff"),
            item("track", "04b37e88dba24967b9dac8eb8567ff39_07d7f906fc96ee11b75e000d3a428fff")
        );
        assert_eq!(kind("https://www.bandlab.com/post/07d7f906-fc96-ee11-b75e-000d3a428fff"), item("post", "07d7f906-fc96-ee11-b75e-000d3a428fff"));
        assert_eq!(kind("https://www.bandlab.com/revision/014de0a4-7d82-ea11-a94c-0003ffd19c0f"), item("revision", "014de0a4-7d82-ea11-a94c-0003ffd19c0f"));
        assert_eq!(
            kind("https://www.bandlab.com/embed/?blur=false&id=014de0a4-7d82-ea11-a94c-0003ffd19c0f"),
            item("embed", "014de0a4-7d82-ea11-a94c-0003ffd19c0f")
        );
        assert_eq!(
            kind("https://www.bandlab.com/davesnothome69/albums/89b79ea6-de42-ed11-b495-00224845aac7"),
            Some(Kind::List("albums".into(), "89b79ea6-de42-ed11-b495-00224845aac7".into()))
        );
        assert_eq!(
            kind("https://www.bandlab.com/embed/collection/?id=12cc6f7f-951b-ee11-907c-00224844f303"),
            Some(Kind::List("embed".into(), "12cc6f7f-951b-ee11-907c-00224844f303".into()))
        );
        assert_eq!(kind("https://www.bandlab.com/albums/89b79ea6-de42-ed11-b495-00224845aac7"), Some(Kind::List("albums".into(), "89b79ea6-de42-ed11-b495-00224845aac7".into())));
        assert_eq!(kind("https://www.bandlab.com/davesnothome69"), None);
        assert_eq!(kind("https://www.bandlab.com/feed/trending"), None);
    }

    #[test]
    fn parsing() {
        let r = serde_json::json!({"id": "02d7", "song": {"name": "sweet black"}, "mixdown": {"file": "https://s/x.m4a", "duration": 54.63},
            "creator": {"name": "J", "username": "j"}, "createdOn": "2023-12-10T01:32:53Z"});
        let m = parse_revision(&r, None).unwrap();
        assert_eq!(m.title, "sweet black");
        assert_eq!(m.webpage_url, "https://www.bandlab.com/revision/02d7");
        assert!(m.formats[0].is_audio_only());
        assert_eq!(m.formats[0].ext, "m4a");
        let v = serde_json::json!({"id": "5c", "caption": "backing\nvocals", "video": {"url": "https://v/x.mp4"}});
        assert_eq!(parse_video(&v, None).unwrap().title, "backing vocals");
    }
}
