//! Rumble, as yt-dlp's rumble.py reads it:
//! - Embeds (`rumble.com/embed/[<pub>.]<id>`): the embed player's JSON (`embedJS/u3`), whose `ua` map holds the MP4
//!   and WebM renditions by height, the HLS master, audio-only and "timeline" (preview) files, plus captions.
//! - Video pages (`rumble.com/v<id>-<slug>.html`): the page names its embed, whose JSON gives the formats; the page
//!   adds the view and like counts and the description.
//! - Channels and users (`rumble.com/c/<name>`, `/user/<name>`): every `?page=N` of the channel's video links.
//!   Listing pages (`rumble.com/videos`, `/browse/...`, `/search/...`) give the videos of that one page.
//!
//! Rumble often answers a Cloudflare bot check from some networks; dx reports that as BLOCKED.

use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, ju64, path_parts, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
enum Kind {
    Embed(String),
    Page(String),
    Channel(String),
    Listing,
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    if crate::extract::util::host(url) != "rumble.com" {
        return None;
    }
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let alnum = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
    match s.as_slice() {
        ["embed", id, ..] => {
            let id = id.rsplit('.').next().unwrap_or(id);
            alnum(id).then(|| Kind::Embed(id.to_string()))
        }
        ["c" | "user", name, ..] => Some(Kind::Channel(name.to_string())),
        ["videos"] | ["browse", ..] | ["search", ..] => Some(Kind::Listing),
        [one] if one.starts_with('v') && !one.starts_with("videos") && one.len() > 1 => {
            one[1..].chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-')).then(|| Kind::Page(one.to_string()))
        }
        _ => None,
    }
}

/// The embed id a video page names: its embed `<iframe>`/`<script>`, its JSON-LD `embedUrl`, or a `Rumble("play", ...)`.
fn embed_id(html: &str) -> Option<String> {
    static EMBED: OnceLock<Regex> = OnceLock::new();
    static PLAY: OnceLock<Regex> = OnceLock::new();
    let re = EMBED.get_or_init(|| {
        Regex::new(r#"(?:<(?:script|iframe)[^>]+\bsrc=|["']embedUrl["']\s*:\s*)["']https?://(?:www\.)?rumble\.com/embed/(?:[0-9a-z]+\.)?([0-9a-z]+)"#).unwrap()
    });
    if let Some(c) = re.captures(html) {
        return Some(c[1].to_string());
    }
    let play = PLAY.get_or_init(|| Regex::new(r#"<script>[^<]*\bRumble\(\s*"play"\s*,\s*\{[^}]*['"]?video['"]?\s*:\s*['"]([0-9a-z]+)['"]"#).unwrap());
    play.captures(html).map(|c| c[1].to_string())
}

/// Formats from the embed JSON's `ua` map (tar archives left out, as yt-dlp does).
fn formats(video: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    let fps = jnum(video, &["fps"]);
    for (kind, info) in video["ua"].as_object().into_iter().flatten() {
        if kind == "tar" {
            continue;
        }
        let items: Vec<(Option<String>, &Value)> = match info {
            Value::Object(m) => m.iter().map(|(h, v)| (Some(h.clone()), v)).collect(),
            Value::Array(a) => a.iter().map(|v| (None, v)).collect(),
            _ => continue,
        };
        for (key, item) in items {
            let Some(u) = jstr(item, &["url"]) else { continue };
            let m = &item["meta"];
            if kind == "hls" {
                out.push(Format::hls("hls", &u));
                continue;
            }
            let height = jnum(m, &["h"]).map(|h| h as u32).or_else(|| key.as_deref().and_then(|k| k.parse().ok()));
            let id = match height {
                Some(h) => format!("{kind}-{h}p"),
                None => kind.clone(),
            };
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| if kind == "webm" { "webm".into() } else { "mp4".into() });
            let mut f = Format::http(&id, &u, &ext);
            f.height = height;
            f.width = jnum(m, &["w"]).map(|w| w as u32);
            f.tbr = jnum(m, &["bitrate"]);
            f.filesize = ju64(m, &["size"]);
            match kind.as_str() {
                "audio" => f.vcodec = Some("none".into()),
                "timeline" => {
                    f.acodec = Some("none".into());
                    f.format_note = Some("Timeline".into());
                }
                _ => f.fps = fps,
            }
            out.push(f);
        }
    }
    out
}

fn embed_media(video: &Value, id: &str) -> Result<Media> {
    if video.is_null() || video.as_object().is_some_and(|o| o.is_empty()) {
        return Err(ExtractError::unavailable(format!("Rumble: no video {id}")));
    }
    let fmts = formats(video);
    if fmts.is_empty() {
        let msg = jstr(video, &["sys", "msg"]).unwrap_or_else(|| "no playable formats".into());
        return Err(ExtractError::unavailable(format!("Rumble: {msg}")));
    }
    let live = video["live"].as_i64();
    let is_live = live == Some(2);
    let subtitles: BTreeMap<String, Vec<Subtitle>> = video["cc"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(lang, s)| Some((lang.clone(), vec![Subtitle { url: jstr(s, &["path"])?, ext: "vtt".into(), name: jstr(s, &["language"]) }])))
        .collect();
    let mut thumbs: Vec<Thumbnail> = video["t"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Some(Thumbnail { url: jstr(t, &["i"])?, width: jnum(t, &["w"]).map(|x| x as u32), height: jnum(t, &["h"]).map(|x| x as u32) }))
        .collect();
    if thumbs.is_empty() {
        if let Some(i) = jstr(video, &["i"]) {
            thumbs.push(Thumbnail { url: i, width: None, height: None });
        }
    }
    let ts = jstr(video, &["pubDate"]).and_then(|d| unix_from_iso(&d));
    let author = jstr(video, &["author", "name"]);
    Ok(Media {
        id: id.to_string(),
        title: jstr(video, &["title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.to_string()),
        extractor: "RumbleEmbed".into(),
        webpage_url: format!("https://rumble.com/embed/{id}/"),
        uploader: author.clone(),
        channel: author,
        channel_id: jstr(video, &["author", "url"]).and_then(|u| u.trim_end_matches('/').rsplit('/').next().map(str::to_string)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: if is_live { None } else { jnum(video, &["duration"]) },
        is_live: Some(is_live),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats: fmts,
        subtitles,
        ..Default::default()
    })
}

/// Rumble's Cloudflare check: a 403 challenge (already BLOCKED in `Http`), or, through a client that follows
/// redirects, a redirect loop back to the challenge.
fn challenge(e: ExtractError) -> ExtractError {
    if e.code == "NETWORK" && e.message.contains("too many redirects") {
        ExtractError::blocked("rumble.com")
    } else {
        e
    }
}

async fn embed(http: &Http, id: &str) -> Result<Media> {
    let v = http.get_json(&format!("https://rumble.com/embedJS/u3/?request=video&ver=2&v={id}"), &[]).await.map_err(challenge)?;
    embed_media(&v, id)
}

/// `1.2K` → 1200.
fn count(s: &str) -> Option<u64> {
    let s = s.trim().replace(',', "");
    let (num, mul) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1e3),
        'M' | 'm' => (&s[..s.len() - 1], 1e6),
        _ => (s.as_str(), 1.0),
    };
    num.parse::<f64>().ok().map(|n| (n * mul).round() as u64)
}

/// The video links a channel or listing page shows: its `videostream__link` anchors, and the video records today's
/// channel pages carry as JSON (`"relative_url":"/v....html","by":{...,"url":"<channel>"}`), those of `owner` only.
fn page_links(html: &str, owner: Option<&str>) -> Vec<String> {
    static JSON: OnceLock<Regex> = OnceLock::new();
    let json = JSON.get_or_init(|| Regex::new(r#""relative_url":"(/v[\w.-]+\.html)"(?:,"by":\{"type":"\w+","url":"([^"]+)")?"#).unwrap());
    let mut out = anchor_links(html);
    if let Some(owner) = owner {
        let want = format!("/{}", owner.to_lowercase());
        for c in json.captures_iter(html) {
            if c.get(2).is_some_and(|by| by.as_str().to_lowercase().trim_end_matches('/').ends_with(&want)) {
                let u = url_join("https://rumble.com/", &c[1]);
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        }
    }
    out
}

fn anchor_links(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"<a\b[^>]*>").unwrap());
    static HREF: OnceLock<Regex> = OnceLock::new();
    let href = HREF.get_or_init(|| Regex::new(r#"\bhref=(?:"([^"]+)"|'([^']+)'|([^\s>]+))"#).unwrap());
    let mut seen = std::collections::HashSet::new();
    re.find_iter(html)
        .map(|m| m.as_str())
        .filter(|tag| tag.contains("videostream__link") || tag.contains("video-item--a"))
        .filter_map(|tag| href.captures(tag).and_then(|c| c.get(1).or(c.get(2)).or(c.get(3)).map(|x| html_unescape(x.as_str()))))
        .map(|h| url_join("https://rumble.com/", &h))
        .filter(|u| seen.insert(u.clone()))
        .collect()
}

fn page_number(url: &str, n: u32) -> String {
    let Ok(mut u) = url::Url::parse(url) else { return url.to_string() };
    u.set_fragment(None);
    let pairs: Vec<(String, String)> = u.query_pairs().filter(|(k, _)| k != "page").map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    u.query_pairs_mut().clear().extend_pairs(pairs).append_pair("page", &n.to_string());
    u.to_string()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Embed(id) => Ok(Extracted::Video(embed(http, &id).await?)),
        Kind::Page(slug) => {
            let (final_url, html) = http.get_text(url, &[]).await.map_err(challenge)?;
            let id = embed_id(&html).ok_or_else(|| ExtractError::unavailable(format!("Rumble: no video on {slug}")))?;
            let mut m = embed(http, &id).await?;
            static VIEWS: OnceLock<Regex> = OnceLock::new();
            static LIKES: OnceLock<Regex> = OnceLock::new();
            static DESC: OnceLock<Regex> = OnceLock::new();
            static RELEASE: OnceLock<Regex> = OnceLock::new();
            m.view_count = VIEWS.get_or_init(|| Regex::new(r#""userInteractionCount"\s*:\s*(\d+)"#).unwrap()).captures(&html).and_then(|c| c[1].parse().ok());
            m.like_count = LIKES
                .get_or_init(|| Regex::new(r#"<span data-js="rumbles_up_votes">\s*([\d,.KM]+)"#).unwrap())
                .captures(&html)
                .and_then(|c| count(&c[1]));
            m.description = DESC
                .get_or_init(|| Regex::new(r#"(?s)<(?:div|p)[^>]*class="[^"]*\bmedia-description\b[^"]*"[^>]*>(.*?)</(?:div|p)>"#).unwrap())
                .captures(&html)
                .map(|c| html_unescape(&Regex::new(r"<[^>]+>").map(|t| t.replace_all(&c[1], "").into_owned()).unwrap_or_default()).trim().to_string())
                .filter(|d| !d.is_empty());
            if let Some(t) = RELEASE
                .get_or_init(|| Regex::new(r#"(?:Livestream begins|Streamed on):\s+<time datetime="([^"]+)"#).unwrap())
                .captures(&html)
                .and_then(|c| unix_from_iso(&c[1]))
            {
                m.timestamp = m.timestamp.or(Some(t));
                m.upload_date = m.timestamp.map(date_from_unix);
            }
            m.webpage_url = final_url;
            m.extractor = "Rumble".into();
            Ok(Extracted::Video(m))
        }
        Kind::Channel(name) => {
            let base = format!("https://rumble.com/{}/{name}", path_parts(url).first().map(String::as_str).unwrap_or("c"));
            let mut entries = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for n in 1..=1000 {
                let html = match http.get_text(&page_number(&base, n), &[]).await.map_err(challenge) {
                    Ok((_, h)) => h,
                    Err(e) if e.code == "NOT_FOUND" && n > 1 => break,
                    Err(e) => return Err(e),
                };
                let links = page_links(&html, Some(&name));
                let before = entries.len();
                entries.extend(links.into_iter().filter(|l| seen.insert(l.clone())).map(|u| Entry { url: u, ..Default::default() }));
                if entries.len() == before {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist { id: name.clone(), title: name, extractor: "RumbleChannel".into(), webpage_url: base, uploader: None, entries }))
        }
        Kind::Listing => {
            let (final_url, html) = http.get_text(url, &[]).await.map_err(challenge)?;
            let entries = page_links(&html, None).into_iter().map(|u| Entry { url: u, ..Default::default() }).collect();
            let title = crate::extract::util::html_title(&html).unwrap_or_else(|| "Rumble".into());
            let id = final_url.trim_start_matches("https://rumble.com/").to_string();
            Ok(Extracted::Playlist(Playlist { id, title, extractor: "Rumble".into(), webpage_url: final_url, uploader: None, entries }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(kind("https://rumble.com/embed/v5pv5f"), Some(Kind::Embed("v5pv5f".into())));
        assert_eq!(kind("https://rumble.com/embed/ufe9n.v5pv5f"), Some(Kind::Embed("v5pv5f".into())));
        assert_eq!(kind("https://rumble.com/vdmum1-moose-the-dog-helps-girls-dig-a-snow-fort.html"), Some(Kind::Page("vdmum1-moose-the-dog-helps-girls-dig-a-snow-fort.html".into())));
        assert_eq!(kind("http://www.rumble.com/vDMUM1?key=value"), Some(Kind::Page("vDMUM1".into())));
        assert_eq!(kind("https://rumble.com/c/Styxhexenhammer666"), Some(Kind::Channel("Styxhexenhammer666".into())));
        assert_eq!(kind("https://rumble.com/user/goldenpoodleharleyeuna"), Some(Kind::Channel("goldenpoodleharleyeuna".into())));
        assert_eq!(kind("https://rumble.com/videos?page=2"), Some(Kind::Listing));
        assert_eq!(kind("https://rumble.com/browse/live"), Some(Kind::Listing));
        assert_eq!(kind("https://rumble.com/account/x"), None);
    }

    #[test]
    fn pages_and_embeds() {
        let html = r#"<script type="application/ld+json">[{"embedUrl":"https://rumble.com/embed/vb0ofn/"}]</script>
            <a class="videostream__link link" draggable="false" href="/v4abc-x.html"></a><a class=video-item--a href=/v5def-y.html>"#;
        assert_eq!(embed_id(html).as_deref(), Some("vb0ofn"));
        assert_eq!(embed_id(r#"<script>Rumble("play", {"video":"v26pcdc","div":"x"});</script>"#).as_deref(), Some("v26pcdc"));
        assert_eq!(page_links(html, None), vec!["https://rumble.com/v4abc-x.html".to_string(), "https://rumble.com/v5def-y.html".to_string()]);
        let channel = r#"{"url":"https://rumble.com/v14yg9l-a.html","relative_url":"/v14yg9l-a.html","by":{"type":"user","url":"https://rumble.com/user/Poodle"}},
            {"relative_url":"/v9other-b.html","by":{"type":"channel","url":"https://rumble.com/c/Other"}}"#;
        assert_eq!(page_links(channel, Some("poodle")), vec!["https://rumble.com/v14yg9l-a.html".to_string()]);
        assert_eq!(count("1.2K"), Some(1200));
        let v = json!({"title": "Winter-loving dog &amp; girls", "live": 0, "fps": 30, "duration": 103, "pubDate": "2021-02-07T01:49:38+00:00",
            "author": {"name": "LovingMontana", "url": "https://rumble.com/c/c-546523"},
            "ua": {"mp4": {"360": {"url": "https://sp.rmbl.ws/a.mp4", "meta": {"bitrate": 800, "size": 1000, "w": 640, "h": 360}}},
                   "hls": {"auto": {"url": "https://rumble.com/hls-vod/a/playlist.m3u8", "meta": {}}},
                   "tar": {"360": {"url": "https://x/a.tar"}},
                   "timeline": {"180": {"url": "https://sp.rmbl.ws/t.mp4", "meta": {"h": 180}}}},
            "cc": {"en": {"path": "https://x/en.vtt", "language": "English"}}, "t": [{"i": "https://x/t.jpg", "w": 1280, "h": 720}]});
        let m = embed_media(&v, "vb0ofn").unwrap();
        assert_eq!(m.title, "Winter-loving dog & girls");
        assert_eq!(m.formats.len(), 3);
        assert!(m.formats.iter().any(|f| f.format_id == "mp4-360p" && f.fps == Some(30.0)));
        assert!(m.formats.iter().any(|f| f.format_id == "timeline-180p" && f.acodec.as_deref() == Some("none")));
        assert_eq!(m.timestamp, Some(1612662578));
        assert_eq!(m.channel_id.as_deref(), Some("c-546523"));
        assert_eq!(m.subtitles["en"].len(), 1);
    }
}
