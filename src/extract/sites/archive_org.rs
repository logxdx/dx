//! Internet Archive items (`archive.org/details/<id>[/<file>]`, `/embed/<id>`) through the metadata API. An item with
//! one video is that video (its original and the Archive's derived copies as formats); an item of several tracks or
//! videos is a playlist of them.

use crate::extract::util::{date_from_iso, enc, host, jstr, json_after_re, meta, path_parts, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const VIDEO: &[&str] = &["mp4", "webm", "ogv", "mkv", "mov", "avi", "mpeg", "mpg", "m4v"];
const AUDIO: &[&str] = &["mp3", "ogg", "flac", "m4a", "opus", "wav", "aiff"];

pub fn matches(url: &str) -> bool {
    item(url).is_some() || yt_archive(url).is_some()
}

/// A YouTube video saved by the Wayback Machine (`web.archive.org/web/<date>/https://www.youtube.com/watch?v=<id>`,
/// `ytarchive:<id>[:<date>]`): its id and the capture date the link names.
fn yt_archive(url: &str) -> Option<(String, Option<String>)> {
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    static WEB: OnceLock<Regex> = OnceLock::new();
    let prefix = PREFIX.get_or_init(|| Regex::new(r"^ytarchive:([0-9A-Za-z_-]{11})(?::([0-9]{14}))?$").unwrap());
    if let Some(c) = prefix.captures(url) {
        return Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())));
    }
    let web = WEB.get_or_init(|| {
        Regex::new(
            r"(?x)^(?:https?://)?web\.archive\.org/
            (?:web/)?(?:(?P<date>[0-9]{14})?[0-9A-Za-z_*]*/)?
            (?:https?(?::|%3[Aa])//)?(?:
                (?:\w+\.)?youtube\.com(?::(?:80|443))?/watch(?:\.php)?(?:\?|%3[fF])(?:[^\#]+(?:&|%26))?v(?:=|%3[dD])
                |wayback-fakeurl\.archive\.org/yt/
            )
            (?P<id>[0-9A-Za-z_-]{11})(?:%26|[\#&]|$)",
        )
        .unwrap()
    });
    let c = web.captures(url)?;
    Some((c["id"].to_string(), c.name("date").map(|m| m.as_str().to_string())))
}

/// YouTube's old itags: (extension, height, video codec, audio codec).
fn itag_info(itag: &str) -> Option<(&'static str, Option<u32>, &'static str, &'static str)> {
    Some(match itag {
        "5" => ("flv", Some(240), "h263", "mp3"),
        "6" => ("flv", Some(270), "h263", "mp3"),
        "13" | "36" => ("3gp", None, "mp4v", "aac"),
        "17" => ("3gp", Some(144), "mp4v", "aac"),
        "18" => ("mp4", Some(360), "h264", "aac"),
        "22" => ("mp4", Some(720), "h264", "aac"),
        "34" => ("flv", Some(360), "h264", "aac"),
        "35" => ("flv", Some(480), "h264", "aac"),
        "37" => ("mp4", Some(1080), "h264", "aac"),
        "38" => ("mp4", Some(3072), "h264", "aac"),
        "43" => ("webm", Some(360), "vp8", "vorbis"),
        "44" => ("webm", Some(480), "vp8", "vorbis"),
        "45" => ("webm", Some(720), "vp8", "vorbis"),
        "46" => ("webm", Some(1080), "vp8", "vorbis"),
        "59" | "78" => ("mp4", Some(480), "h264", "aac"),
        "133" => ("mp4", Some(240), "h264", "none"),
        "134" => ("mp4", Some(360), "h264", "none"),
        "135" | "212" => ("mp4", Some(480), "h264", "none"),
        "136" | "298" => ("mp4", Some(720), "h264", "none"),
        "137" | "299" => ("mp4", Some(1080), "h264", "none"),
        "160" => ("mp4", Some(144), "h264", "none"),
        "264" => ("mp4", Some(1440), "h264", "none"),
        "266" => ("mp4", Some(2160), "h264", "none"),
        "139" | "140" | "141" | "256" | "258" => ("m4a", None, "none", "aac"),
        "171" | "172" => ("webm", None, "none", "vorbis"),
        "249" | "250" | "251" => ("webm", None, "none", "opus"),
        "278" => ("webm", Some(144), "vp9", "none"),
        "242" => ("webm", Some(240), "vp9", "none"),
        "243" => ("webm", Some(360), "vp9", "none"),
        "244" | "245" | "246" => ("webm", Some(480), "vp9", "none"),
        "247" | "302" => ("webm", Some(720), "vp9", "none"),
        "248" | "303" => ("webm", Some(1080), "vp9", "none"),
        "271" | "308" => ("webm", Some(1440), "vp9", "none"),
        "272" | "313" | "315" => ("webm", Some(2160), "vp9", "none"),
        _ => return None,
    })
}

/// One archived stream of the Wayback Machine's video index.
fn yt_format(f: &Value, video_only: bool, audio_only: bool) -> Option<Format> {
    let u = jstr(f, &["url"]).filter(|u| u.starts_with("http"))?;
    let itag = crate::extract::util::query_param(&u, "itag").unwrap_or_else(|| "0".into());
    let info = itag_info(&itag);
    let ext = jstr(f, &["ext"]).or_else(|| info.map(|i| i.0.to_string())).unwrap_or_else(|| "mp4".into());
    let mut fm = Format::http(&format!("{itag}-{}", jstr(f, &["timestamp"]).unwrap_or_default()), &format!("https://web.archive.org/web/2id_/{u}"), &ext);
    if let Some((_, h, v, a)) = info {
        fm.height = h;
        fm.vcodec = Some(v.into());
        fm.acodec = Some(a.into());
    }
    if video_only {
        fm.acodec = Some("none".into());
    }
    if audio_only {
        fm.vcodec = Some("none".into());
    }
    fm.filesize = crate::extract::util::query_param(&u, "clen").and_then(|c| c.parse().ok());
    Some(fm)
}

/// Title and the rest from a saved watch page (the 2020s player response, else the page's own tags).
fn yt_page_meta(html: &str) -> Option<Media> {
    static PR: OnceLock<Regex> = OnceLock::new();
    let re = PR.get_or_init(|| Regex::new(r#"(?:window\s*\[\s*["']ytInitialPlayerResponse["']\s*\]|ytInitialPlayerResponse)\s*=[(\s]*"#).unwrap());
    let pr = json_after_re(html, re).unwrap_or(Value::Null);
    let vd = &pr["videoDetails"];
    let mf = &pr["microformat"]["playerMicroformatRenderer"];
    let page_title = crate::extract::util::html_title(html).and_then(|t| {
        let t = t.trim();
        t.strip_prefix("YouTube - ").or_else(|| t.strip_suffix(" - YouTube")).map(|s| s.trim().to_string())
    });
    let title = jstr(vd, &["title"])
        .or_else(|| jstr(mf, &["title", "simpleText"]))
        .or(page_title)
        .or_else(|| meta(html, &["og:title", "twitter:title", "title"]))
        .filter(|t| !t.is_empty())?;
    let date = jstr(mf, &["uploadDate"]).or_else(|| jstr(mf, &["publishDate"])).or_else(|| meta(html, &["uploadDate", "datePublished"]));
    Some(Media {
        title,
        description: jstr(vd, &["shortDescription"]).or_else(|| meta(html, &["description", "og:description"])),
        uploader: jstr(vd, &["author"]),
        channel_id: jstr(vd, &["channelId"]).or_else(|| jstr(mf, &["externalChannelId"])),
        duration: jstr(vd, &["lengthSeconds"]).and_then(|s| s.parse().ok()).or_else(|| jstr(mf, &["lengthSeconds"]).and_then(|s| s.parse().ok())),
        upload_date: date.as_deref().and_then(date_from_iso),
        ..Default::default()
    })
}

async fn extract_yt_archive(http: &Http, id: &str, date: Option<String>) -> Result<Extracted> {
    let info = http.get_json(&format!("https://web.archive.org/__wb/videoinfo?vtype=youtube&vid={id}"), &[]).await?;
    let mut formats = Vec::new();
    if info["dmux"].as_bool() == Some(true) {
        formats.extend(info["formats"]["video"].as_array().into_iter().flatten().filter_map(|f| yt_format(f, true, false)));
        formats.extend(info["formats"]["audio"].as_array().into_iter().flatten().filter_map(|f| yt_format(f, false, true)));
    } else {
        formats.extend(info["formats"].as_array().into_iter().flatten().filter_map(|f| yt_format(f, false, false)));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("the Wayback Machine has not archived this YouTube video"));
    }
    // The saved watch page: the newer layouts (from mid 2020) carry the most; the Wayback Machine sends a date to the
    // nearest capture it has.
    let mut tries: Vec<String> = Vec::new();
    tries.push("20200701000000".into());
    tries.extend(date);
    tries.extend(["20050214000000".to_string(), "20500101000000".to_string()]);
    let mut found = None;
    for d in tries.iter().take(4) {
        let page = format!("https://web.archive.org/web/{d}if_/http://www.youtube.com/watch?v={id}");
        if let Ok((_, html)) = http.get_text(&page, &[]).await {
            if let Some(m) = yt_page_meta(&html) {
                found = Some(m);
                break;
            }
        }
    }
    let m = found.unwrap_or_default();
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: if m.title.is_empty() { id.to_string() } else { m.title.clone() },
        extractor: "web.archive:youtube".into(),
        webpage_url: format!("https://web.archive.org/web/http://www.youtube.com/watch?v={id}"),
        thumbnail: Some(format!("https://web.archive.org/web/2id_/http://i.ytimg.com/vi/{id}/hqdefault.jpg")),
        formats,
        ..m
    }))
}

/// The item id and the file inside it, if the link names one.
fn item(url: &str) -> Option<(String, Option<String>)> {
    if host(url) != "archive.org" {
        return None;
    }
    let p = path_parts(url);
    if !matches!(p.first().map(String::as_str), Some("details" | "embed")) {
        return None;
    }
    let id = p.get(1)?.clone();
    let file = (p.len() > 2).then(|| {
        p[2..].iter().map(|s| url::form_urlencoded::parse(format!("x={s}").as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default()).collect::<Vec<_>>().join("/")
    });
    Some((id, file))
}

fn first(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => a.first().and_then(|x| x.as_str()).map(str::to_string),
        _ => None,
    }
}

fn media_ext(name: &str) -> Option<String> {
    let e = url_ext(&format!("https://x/{}", enc(name).replace("%2F", "/")))?;
    (VIDEO.contains(&e.as_str()) || AUDIO.contains(&e.as_str())).then_some(e)
}

fn format_for(id: &str, f: &Value) -> Option<Format> {
    let name = jstr(f, &["name"])?;
    let ext = media_ext(&name)?;
    let link = format!("https://archive.org/download/{id}/{}", name.split('/').map(enc).collect::<Vec<_>>().join("/").replace('+', "%20"));
    let mut fm = Format::http(&name, &link, &ext);
    fm.filesize = jstr(f, &["size"]).and_then(|s| s.parse().ok());
    fm.width = jstr(f, &["width"]).and_then(|s| s.parse().ok());
    fm.height = jstr(f, &["height"]).and_then(|s| s.parse().ok());
    fm.format_note = jstr(f, &["format"]);
    fm.preference = Some(if jstr(f, &["source"]).as_deref() == Some("original") { 1 } else { 0 });
    if AUDIO.contains(&ext.as_str()) {
        fm = fm.audio_only(match ext.as_str() {
            "mp3" => "mp3",
            "ogg" | "opus" => "opus",
            "flac" => "flac",
            "m4a" => "aac",
            _ => "unknown",
        });
    }
    Some(fm)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((id, date)) = yt_archive(url) {
        return extract_yt_archive(http, &id, date).await;
    }
    let (id, file) = item(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d: Value = http.get_json(&format!("https://archive.org/metadata/{id}"), &[]).await?;
    if d.get("metadata").is_none() {
        return Err(ExtractError::unavailable(format!("archive.org has no item {id}")));
    }
    if d["is_dark"].as_bool() == Some(true) {
        return Err(ExtractError::unavailable("this archive.org item is not public"));
    }
    let md = &d["metadata"];
    let files: Vec<&Value> = d["files"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let title = md.get("title").and_then(first).unwrap_or_else(|| id.clone());
    let base = |m: Media| Media {
        extractor: "archive.org".into(),
        uploader: md.get("creator").and_then(first),
        upload_date: md.get("date").and_then(first).or_else(|| md.get("publicdate").and_then(first)).and_then(|d| date_from_iso(&d)),
        description: md.get("description").and_then(first),
        thumbnail: Some(format!("https://archive.org/services/img/{id}")),
        tags: md.get("subject").map(|s| match s {
            Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            Value::String(s) => s.split(';').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
            _ => vec![],
        }).unwrap_or_default(),
        ..m
    };

    // The original media files, each with the copies derived from it.
    let originals: Vec<&Value> = files
        .iter()
        .copied()
        .filter(|f| jstr(f, &["source"]).as_deref() == Some("original"))
        .filter(|f| jstr(f, &["name"]).is_some_and(|n| media_ext(&n).is_some()))
        .collect();
    let group = |orig: &str| -> Vec<Format> {
        files
            .iter()
            .filter(|f| jstr(f, &["name"]).as_deref() == Some(orig) || jstr(f, &["original"]).as_deref() == Some(orig))
            .filter_map(|f| format_for(&id, f))
            .collect()
    };

    if let Some(name) = file {
        let formats = group(&name);
        if formats.is_empty() {
            return Err(ExtractError::unavailable(format!("{name} is not a media file of archive.org item {id}")));
        }
        let f = files.iter().find(|f| jstr(f, &["name"]).as_deref() == Some(name.as_str()));
        let track_title = f.and_then(|f| jstr(f, &["title"])).unwrap_or_else(|| name.rsplit('/').next().unwrap_or(&name).to_string());
        return Ok(Extracted::Video(base(Media {
            id: format!("{id}/{name}"),
            title: track_title,
            webpage_url: format!("https://archive.org/details/{id}/{}", enc(&name)),
            duration: f.and_then(|f| jstr(f, &["length"])).and_then(|l| crate::extract::util::parse_duration(&l)),
            formats,
            ..Default::default()
        })));
    }
    match originals.len() {
        0 => Err(ExtractError::unavailable(format!("archive.org item {id} has no audio or video"))),
        1 => {
            let name = jstr(originals[0], &["name"]).unwrap_or_default();
            Ok(Extracted::Video(base(Media {
                id: id.clone(),
                title,
                webpage_url: format!("https://archive.org/details/{id}"),
                duration: jstr(originals[0], &["length"]).and_then(|l| crate::extract::util::parse_duration(&l)),
                formats: group(&name),
                ..Default::default()
            })))
        }
        _ => Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title,
            extractor: "archive.org".into(),
            webpage_url: format!("https://archive.org/details/{id}"),
            uploader: md.get("creator").and_then(first),
            entries: originals
                .iter()
                .filter_map(|f| {
                    let name = jstr(f, &["name"])?;
                    Some(Entry {
                        url: format!("https://archive.org/details/{id}/{}", name.split('/').map(enc).collect::<Vec<_>>().join("/")),
                        id: Some(format!("{id}/{name}")),
                        title: jstr(f, &["title"]).or(Some(name)),
                        duration: jstr(f, &["length"]).and_then(|l| crate::extract::util::parse_duration(&l)),
                        uploader: None,
                    })
                })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn items() {
        assert_eq!(super::item("https://archive.org/details/Cops1922"), Some(("Cops1922".into(), None)));
        assert_eq!(super::item("https://archive.org/details/x/a%20b.mp3"), Some(("x".into(), Some("a b.mp3".into()))));
        assert_eq!(super::item("https://archive.org/search?q=x"), None);
    }

    #[test]
    fn youtube_captures() {
        let y = |u: &str| super::yt_archive(u);
        let id = |i: &str, d: Option<&str>| Some((i.to_string(), d.map(str::to_string)));
        assert_eq!(y("https://web.archive.org/web/20150415002341/https://www.youtube.com/watch?v=aYAGB11YrSs"), id("aYAGB11YrSs", Some("20150415002341")));
        assert_eq!(y("https://web.archive.org/web/2oe/http://wayback-fakeurl.archive.org/yt/97t7Xj_iBv0"), id("97t7Xj_iBv0", None));
        assert_eq!(y("https://web.archive.org/web/20120712231619/http://www.youtube.com/watch?v=AkhihxRKcrs&gl=US&hl=en"), id("AkhihxRKcrs", Some("20120712231619")));
        assert_eq!(y("https://web.archive.org/https://www.youtube.com/watch?v=1JYutPM8O6E"), id("1JYutPM8O6E", None));
        assert_eq!(y("web.archive.org/https://www.youtube.com/watch?v=dWW7qP423y8"), id("dWW7qP423y8", None));
        assert_eq!(y("https://web.archive.org/web/20200827003909if_/http://www.youtube.com/watch?v=6Dh-RL__uN4"), id("6Dh-RL__uN4", Some("20200827003909")));
        assert_eq!(y("https://web.archive.org/web/*/https://www.youtube.com/watch?v=9eO1aasHyTM"), id("9eO1aasHyTM", None));
        assert_eq!(y("https://web.archive.org/web/20120712231619/http%3A//www.youtube.com/watch%3Fgl%3DUS%26v%3DAkhihxRKcrs%26hl%3Den"), id("AkhihxRKcrs", Some("20120712231619")));
        assert_eq!(y("https://web.archive.org/web/20060527081937/http://www.youtube.com:80/watch.php?v=ELTFsLT73fA&amp;search=soccer"), id("ELTFsLT73fA", Some("20060527081937")));
        assert_eq!(y("ytarchive:kbh4T_b4Ixw:20160307085057"), id("kbh4T_b4Ixw", Some("20160307085057")));
        assert_eq!(y("ytarchive:BaW_jenozKc"), id("BaW_jenozKc", None));
        assert_eq!(y("https://web.archive.org/web/2020/https://example.com/"), None);
        let f = super::yt_format(&serde_json::json!({"url": "http://v3.lscache8.c.youtube.com/videoplayback?itag=34&id=1", "ext": "flv", "timestamp": "2011"}), false, false).unwrap();
        assert_eq!((f.format_id.as_str(), f.height, f.ext.as_str()), ("34-2011", Some(360), "flv"));
        assert!(f.url.starts_with("https://web.archive.org/web/2id_/http://v3."));
        let html = r#"<title>YouTube - Me at the zoo</title><meta name="description" content="d">"#;
        assert_eq!(super::yt_page_meta(html).map(|m| m.title).as_deref(), Some("Me at the zoo"));
    }
}
