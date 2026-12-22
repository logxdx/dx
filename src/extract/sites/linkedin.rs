//! LinkedIn public posts (`linkedin.com/posts/<user>_<slug>-activity-<id>-<code>`,
//! `linkedin.com/feed/update/urn:li:activity:<id>`): the public page's `<video data-sources="[...]">` lists the MP4
//! renditions, as in yt-dlp's LinkedInIE. A post shown only to members redirects to the sign-in page. Live events
//! (`/events/<id>`) and LinkedIn Learning courses and videos (`/learning/<course>[/<video>]`) need a signed-in
//! session (`--cookies`), as in yt-dlp's LinkedInEvents and LinkedInLearning extractors.

use crate::extract::util::{host, html_unescape, jnum, json_at, json_ld, jstr, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    post_id(url).is_some() || other(url).is_some()
}

#[derive(Debug, PartialEq)]
enum Other {
    Event(String),
    Course(String),
    Lesson(String, String),
}

/// Live events (`/events/<id>`) and LinkedIn Learning (`/learning/<course>[/<video>]`), which need a session.
fn other(url: &str) -> Option<Other> {
    if host(url) != "linkedin.com" {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["events", id, ..] if ok(id) => Some(Other::Event(id.to_string())),
        ["learning", course, video, ..] if ok(course) && !video.is_empty() => Some(Other::Lesson(course.to_string(), video.to_string())),
        ["learning", course] if ok(course) => Some(Other::Course(course.to_string())),
        _ => None,
    }
}

fn cookie(http: &Http, name: &str) -> Option<String> {
    let c = http.cookie_header("https://www.linkedin.com/")?;
    c.split(';').filter_map(|c| c.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.trim_matches('"').to_string())
}

/// The Learning API's answer for a course (or one of its videos at a height).
async fn learning_api(http: &Http, course: &str, fields: &str, video: Option<(&str, u32)>) -> Result<Value> {
    let csrf = cookie(http, "JSESSIONID").ok_or_else(|| ExtractError::login("LinkedIn Learning needs a signed-in session (pass --cookies with linkedin.com's JSESSIONID and li_at)"))?;
    let mut q = format!("courseSlug={}&fields={}&q=slugs", crate::extract::util::enc(course), crate::extract::util::enc(fields));
    if let Some((v, h)) = video {
        q.push_str(&format!("&videoSlug={}&resolution=_{h}", crate::extract::util::enc(v)));
    }
    let d = http
        .get_json(&format!("https://www.linkedin.com/learning-api/detailedCourses?{q}"), &[("Csrf-Token", &csrf)])
        .await
        .map_err(|e| if e.code == "HTTP_FORBIDDEN" { ExtractError::login("LinkedIn Learning refused this session (signed out, or no Learning access)") } else { e })?;
    d.pointer("/elements/0").cloned().ok_or_else(|| ExtractError::new("NOT_FOUND", format!("LinkedIn Learning: no course {course}")))
}

fn urn_id(v: &Value) -> Option<String> {
    let urn = jstr(v, &["urn"])?;
    Regex::new(r"urn:li:lyndaCourse:\d+,(\d+)").ok()?.captures(&urn).map(|c| c[1].to_string())
}

async fn lesson(http: &Http, course: &str, video: &str) -> Result<Extracted> {
    let mut formats = Vec::new();
    let mut last = Value::Null;
    for (w, h) in [(640u32, 360u32), (960, 540), (1280, 720)] {
        let d = learning_api(http, course, "selectedVideo", Some((video, h))).await?;
        let v = d["selectedVideo"].clone();
        if let Some(u) = jstr(&v, &["url", "progressiveUrl"]) {
            let mut f = Format::http(&format!("progressive-{h}p"), &u, "mp4");
            f.width = Some(w);
            f.height = Some(h);
            formats.push(f);
        }
        last = v;
    }
    let v = last;
    if let Some(a) = jstr(&v, &["audio", "progressiveUrl"]) {
        let mut f = Format::http("audio", &a, "m4a").audio_only("aac");
        f.abr = Some(64.0);
        formats.push(f);
    }
    if let Some(s) = jstr(&v, &["url", "streamingUrl"]) {
        formats.push(Format::hls("hls", &s));
    }
    if formats.is_empty() {
        return Err(ExtractError::login("LinkedIn Learning returned no video (no Learning access on this session?)"));
    }
    let duration = jnum(&v, &["durationInSeconds"]);
    let ts = jnum(&v, &["publishedOn"]).map(|ms| (ms / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: urn_id(&v).unwrap_or_else(|| format!("{course}/{video}")),
        title: jstr(&v, &["title"]).unwrap_or_else(|| video.to_string()),
        extractor: "linkedin:learning".into(),
        webpage_url: format!("https://www.linkedin.com/learning/{course}/{video}"),
        thumbnail: jstr(&v, &["defaultThumbnail"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        duration,
        formats,
        ..Default::default()
    }))
}

async fn course(http: &Http, course: &str) -> Result<Extracted> {
    let d = learning_api(http, course, "chapters,description,title", None).await?;
    let mut entries = Vec::new();
    for ch in d["chapters"].as_array().into_iter().flatten() {
        for v in ch["videos"].as_array().into_iter().flatten() {
            let Some(slug) = jstr(v, &["slug"]) else { continue };
            entries.push(Entry {
                url: format!("https://www.linkedin.com/learning/{course}/{slug}"),
                id: Some(urn_id(v).unwrap_or_else(|| format!("{course}/{slug}"))),
                title: jstr(v, &["title"]),
                duration: jnum(v, &["durationInSeconds"]),
                uploader: None,
            });
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: course.to_string(),
        title: jstr(&d, &["title"]).unwrap_or_else(|| course.to_string()),
        extractor: "linkedin:learning:course".into(),
        webpage_url: format!("https://www.linkedin.com/learning/{course}"),
        uploader: None,
        entries,
    }))
}

/// The `included` objects of the page's hidden `<code>` data blocks.
fn included(html: &str) -> Vec<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<code[^>]*style="display: none"[^>]*>(.*?)</code>"#).unwrap());
    let mut out = Vec::new();
    for c in re.captures_iter(html) {
        let text = html_unescape(c[1].trim().trim_start_matches("<!--").trim_end_matches("-->"));
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            out.extend(v["included"].as_array().cloned().unwrap_or_default());
        }
    }
    out
}

async fn event(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    if cookie(http, "li_at").is_none() {
        return Err(ExtractError::login("LinkedIn shows events only to signed-in members (pass --cookies with linkedin.com's li_at)"));
    }
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/login") || final_url.contains("/authwall") || final_url.contains("/signup") {
        return Err(ExtractError::login("LinkedIn refused this session (signed out?)"));
    }
    let objs = included(&html);
    let of_type = |t: &str| objs.iter().find(|v| jstr(v, &["$type"]).as_deref() == Some(t)).cloned().unwrap_or(Value::Null);
    let ev = of_type("com.linkedin.voyager.dash.events.ProfessionalEvent");
    if jstr(&ev, &["lifecycleState"]).as_deref() == Some("FUTURE") {
        let when = jstr(&ev, &["displayEventTime"]).map(|t| format!(" (scheduled for {t})")).unwrap_or_default();
        return Err(ExtractError::new("NOT_LIVE", format!("LinkedIn: this live event has not started yet{when}")));
    }
    let player = of_type("com.linkedin.videocontent.VideoPlayMetadata");
    let mut formats = Vec::new();
    for s in player["progressiveStreams"].as_array().into_iter().flatten() {
        for loc in s["streamingLocations"].as_array().into_iter().flatten() {
            let Some(u) = jstr(loc, &["url"]) else { continue };
            let ext = jstr(s, &["mediaType"]).and_then(|m| crate::extract::util::mime_ext(&m).map(str::to_string)).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&format!("http-{}", formats.len()), &u, &ext);
            f.width = jnum(s, &["width"]).map(|x| x as u32);
            f.height = jnum(s, &["height"]).map(|x| x as u32);
            f.tbr = jnum(s, &["bitRate"]).map(|x| x / 1000.0);
            f.filesize = jnum(s, &["size"]).map(|x| x as u64);
            if let Some(h) = f.height {
                f.format_id = format!("http-{h}p");
            }
            formats.push(f);
        }
    }
    for a in player["adaptiveStreams"].as_array().into_iter().flatten().filter(|a| jstr(a, &["protocol"]).as_deref() == Some("HLS")) {
        for m in a["masterPlaylists"].as_array().into_iter().flatten() {
            if let Some(u) = jstr(m, &["url"]) {
                formats.push(Format::hls("hls", &u));
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("LinkedIn: this event has no video (audio-only events are not supported)"));
    }
    let ts = jnum(&ev, &["createdAt"]).map(|ms| (ms / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&ev, &["name"]).unwrap_or_else(|| format!("LinkedIn event {id}")),
        extractor: "linkedin:events".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        description: jstr(&ev, &["description", "text"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        duration: jnum(&player, &["duration"]).map(|ms| ms / 1000.0),
        is_live: Some(jstr(&ev, &["lifecycleState"]).as_deref() == Some("ONGOING")),
        formats,
        ..Default::default()
    }))
}

fn post_id(url: &str) -> Option<String> {
    if host(url) != "linkedin.com" {
        return None;
    }
    let p = path_parts(url);
    let digits = |s: &str| s.len() >= 15 && s.bytes().all(|b| b.is_ascii_digit());
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["posts", slug, ..] => {
            // `<user>_<words>-activity-<id>-<4 chars>` (or `-ugcPost-<id>-`).
            let parts: Vec<&str> = slug.rsplit('-').collect();
            parts.get(1).filter(|s| digits(s)).map(|s| s.to_string())
        }
        ["feed", "update", urn, ..] => urn.rsplit(':').next().filter(|s| digits(s)).map(str::to_string),
        _ => None,
    }
}

/// An attribute of an HTML tag, unescaped.
fn attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?s)\s{}\s*=\s*"([^"]*)""#, regex::escape(name))).ok()?;
    re.captures(tag).map(|c| html_unescape(&c[1]))
}

/// The video of a post: from the `<video data-sources>` tag, or from the player's JSON (`"playlist":[{"sources":
/// [...]}]`), which LinkedIn serves instead to a client that takes compressed pages. Returns (formats, captions URL,
/// poster URL, duration).
fn parse_video(html: &str) -> Option<(Vec<Format>, Option<String>, Option<String>, Option<f64>)> {
    if let Some(tag) = Regex::new(r"(?s)<video[^>]+data-sources=[^>]+>").ok()?.find(html) {
        let tag = tag.as_str();
        let sources: Value = serde_json::from_str(&attr(tag, "data-sources")?).ok()?;
        let formats = formats_of(&sources)?;
        return Some((formats, attr(tag, "data-captions-url").filter(|u| u.starts_with("http")), attr(tag, "data-poster-url"), None));
    }
    let at = html.find(r#""playlist":[{"sourceType""#)?;
    let list = json_at(html, at + r#""playlist":"#.len())?;
    let v = list.get(0)?;
    let formats = formats_of(&v["sources"])?;
    let captions = v["textTracks"].as_array().into_iter().flatten().find_map(|t| jstr(t, &["src"]));
    Some((formats, captions, None, v["duration"].as_f64()))
}

fn formats_of(sources: &Value) -> Option<Vec<Format>> {
    let formats: Vec<Format> = sources
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let u = jstr(s, &["src"])?;
            let mime = jstr(s, &["type"]).unwrap_or_default();
            if mime.contains("mpegurl") || mime.contains("mpegURL") {
                return Some(Format::hls("hls", &u));
            }
            let ext = crate::extract::util::mime_ext(&mime).map(str::to_string).unwrap_or_else(|| "mp4".into());
            // The path names the rendition: `.../mp4-720p-30fp-crf28/...`.
            let height = Regex::new(r"mp4-(\d+)p").ok()?.captures(&u).and_then(|c| c[1].parse().ok());
            let mut f = Format::http(&height.map(|h: u32| format!("mp4-{h}p")).unwrap_or_else(|| format!("mp4-{i}")), &u, &ext);
            f.height = height;
            f.tbr = s["data-bitrate"].as_f64().map(|b| b / 1000.0);
            Some(f)
        })
        .collect();
    Some(formats)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match other(url) {
        Some(Other::Event(id)) => return event(http, url, &id).await,
        Some(Other::Course(c)) => return course(http, &c).await,
        Some(Other::Lesson(c, v)) => return lesson(http, &c, &v).await,
        None => {}
    }
    let id = post_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/login") || final_url.contains("/authwall") || final_url.contains("/signup") {
        return Err(ExtractError::login("LinkedIn shows this post only to signed-in members"));
    }
    let (formats, captions, poster, duration) = parse_video(&html).ok_or_else(|| ExtractError::unavailable("this LinkedIn post has no video"))?;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("this LinkedIn post has no video"));
    }
    let uploader = json_ld(&html)
        .iter()
        .find(|v| v["@type"] == "SocialMediaPosting" || v["@type"] == "VideoObject")
        .and_then(|v| jstr(v, &["author", "name"]).or_else(|| jstr(v, &["creator", "name"])));
    let likes = Regex::new(r#"data-num-reactions="(\d+)""#).ok().and_then(|r| r.captures(&html)).and_then(|c| c[1].parse().ok());
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(c) = captions {
        subtitles.insert("en".to_string(), vec![Subtitle { url: c, ext: "vtt".into(), name: None }]);
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title", "twitter:title"]).or_else(|| crate::extract::util::html_title(&html)).unwrap_or_else(|| id.clone()),
        extractor: "linkedin".into(),
        webpage_url: url.split(['?', '#']).next().unwrap_or(url).to_string(),
        description: meta(&html, &["og:description", "description"]),
        uploader,
        duration,
        like_count: likes,
        thumbnail: poster.or_else(|| meta(&html, &["og:image"])),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_and_video() {
        assert_eq!(
            super::post_id("https://www.linkedin.com/posts/the-mathworks_2_what-is-mathworks-cloud-center-activity-7151241570371948544-4Gu7").as_deref(),
            Some("7151241570371948544")
        );
        assert_eq!(
            super::post_id("https://www.linkedin.com/feed/update/urn:li:activity:7016901149999955968/?utm_source=share").as_deref(),
            Some("7016901149999955968")
        );
        assert_eq!(super::post_id("https://www.linkedin.com/in/someone"), None);
        use super::{other, Other};
        assert_eq!(other("https://www.linkedin.com/events/7084656651378536448/comments/"), Some(Other::Event("7084656651378536448".into())));
        assert_eq!(
            other("https://www.linkedin.com/events/27-02energyfreedombyenergyclub7295762520814874625/comments/"),
            Some(Other::Event("27-02energyfreedombyenergyclub7295762520814874625".into()))
        );
        assert_eq!(
            other("https://www.linkedin.com/learning/programming-foundations-fundamentals/welcome?autoplay=true"),
            Some(Other::Lesson("programming-foundations-fundamentals".into(), "welcome".into()))
        );
        assert_eq!(other("https://www.linkedin.com/learning/programming-foundations-fundamentals"), Some(Other::Course("programming-foundations-fundamentals".into())));
        assert_eq!(other("https://www.linkedin.com/in/someone"), None);
        let html = r#"<code style="display: none" id="x">{&quot;included&quot;:[{&quot;$type&quot;:&quot;com.linkedin.voyager.dash.events.ProfessionalEvent&quot;,&quot;name&quot;:&quot;Ev&quot;}]}</code>"#;
        assert_eq!(crate::extract::util::jstr(&super::included(html)[0], &["name"]).as_deref(), Some("Ev"));
        let html = r#"<video class="x" data-sources="[{&quot;src&quot;:&quot;https://dms.licdn.com/playlist/vid/v2/X/mp4-720p-30fp-crf28/0/1?e=1&amp;t=a&quot;,&quot;type&quot;:&quot;video/mp4&quot;,&quot;data-bitrate&quot;:125498}]" data-poster-url="https://media.licdn.com/p.jpg"></video>"#;
        let (f, c, p, _) = super::parse_video(html).unwrap();
        assert_eq!((f[0].height, f[0].url.as_str()), (Some(720), "https://dms.licdn.com/playlist/vid/v2/X/mp4-720p-30fp-crf28/0/1?e=1&t=a"));
        assert_eq!((c, p.as_deref()), (None, Some("https://media.licdn.com/p.jpg")));
        // The player-JSON form of the page.
        let html = r#"<script>{"x":1,"playlist":[{"sourceType":"MI_MANAGED","sources":[{"src":"https://dms.licdn.com/h?e=1&t=a","type":"application/x-mpegURL"},{"src":"https://dms.licdn.com/playlist/vid/v2/X/mp4-360p-30fp-crf28/0/1?e=1","type":"video/mp4"}],"duration":161.894,"textTracks":[{"src":"https://dms.licdn.com/c.vtt","kind":"captions"}]}]}</script>"#;
        let (f, c, _, d) = super::parse_video(html).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].protocol, f[1].height), (crate::extract::Protocol::M3u8, Some(360)));
        assert_eq!((c.as_deref(), d), (Some("https://dms.licdn.com/c.vtt"), Some(161.894)));
    }
}
