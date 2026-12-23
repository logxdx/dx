//! Floatplane (yt-dlp's Floatplane, FloatplaneChannel):
//! - a post (`[www.|beta.]floatplane.com/post/<id>`): needs a subscriber's session (`--cookies` with `sails.sid`),
//!   else LOGIN_REQUIRED. The post lists video/audio attachments; each attachment's delivery info names the CDN
//!   origin and the HLS variants (with their resolution, codecs and bitrates). A post with several attachments is a
//!   playlist of `<post>#dx-item=<attachment id>` links;
//! - a creator or channel (`floatplane.com/channel/<creator>/home[/<channel>]`): its posts, newest first.

use super::common::{clean_html, item_link, re, split_item};
use crate::extract::util::{date_from_unix, enc, jnum, jstr, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const BASE: &str = "https://www.floatplane.com";
const PAGE: usize = 20;

enum Page {
    Post(String),
    Channel(String, Option<String>),
}

fn page(url: &str) -> Option<Page> {
    static POST: OnceLock<regex::Regex> = OnceLock::new();
    static CH: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&POST, r"^https?://(?:(?:www|beta)\.)?floatplane\.com/post/(\w+)").captures(url) {
        return Some(Page::Post(c[1].to_string()));
    }
    let c = re(&CH, r"^https?://(?:(?:www|beta)\.)?floatplane\.com/channel/([\w-]+)/home(?:/([\w-]+))?").captures(url)?;
    Some(Page::Channel(c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    page(url).is_some()
}

fn hdrs() -> [(&'static str, &'static str); 2] {
    [("Origin", BASE), ("Referer", "https://www.floatplane.com/")]
}

/// The HLS variants of a delivery-info document.
fn stream_formats(stream: &Value) -> Vec<Format> {
    let group = &stream["groups"][0];
    let Some(cdn) = group["origins"].as_array().into_iter().flatten().find_map(|o| jstr(o, &["url"]).filter(|u| u.starts_with("http"))) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in group["variants"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]) else { continue };
        if v["enabled"].as_bool() == Some(false) {
            continue;
        }
        let u = url_join(&format!("{}/", cdn.trim_end_matches('/')), u.trim_start_matches('/'));
        let name = jstr(v, &["name"]).unwrap_or_else(|| format!("hls-{}", out.len()));
        let is_hls = u.contains(".m3u8");
        let mut f = if is_hls { Format::hls(&name, &u) } else { Format::http(&name, &u, "mp4") };
        f.format_note = jstr(v, &["label"]);
        f.width = jnum(v, &["meta", "video", "width"]).map(|n| n as u32);
        f.height = jnum(v, &["meta", "video", "height"]).map(|n| n as u32);
        f.vcodec = jstr(v, &["meta", "video", "codec"]);
        f.acodec = jstr(v, &["meta", "audio", "codec"]);
        f.fps = jnum(v, &["meta", "video", "fps"]);
        f.abr = jnum(v, &["meta", "audio", "bitrate", "average"]).map(|b| (b / 1000.0).round());
        let vbr = jnum(v, &["meta", "video", "bitrate", "average"]).map(|b| (b / 1000.0).round());
        f.tbr = match (vbr, f.abr) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        if f.vcodec.is_none() && f.height.is_none() && f.acodec.is_some() {
            f.vcodec = Some("none".into());
        }
        f.http_headers = hdrs().iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        out.push(f);
    }
    out
}

async fn attachment(http: &Http, media: &Value, post: &Value, page: &str) -> Result<Media> {
    let id = jstr(media, &["id"]).ok_or_else(|| ExtractError::parse("Floatplane: attachment without id"))?;
    let typ = jstr(media, &["type"]).unwrap_or_else(|| "video".into());
    let stream = http.get_json(&format!("{BASE}/api/v3/delivery/info?scenario=onDemand&entityId={}", enc(&id)), &hdrs()).await?;
    let meta = http.get_json(&format!("{BASE}/api/v3/content/{typ}?id={}", enc(&id)), &hdrs()).await.unwrap_or_default();
    let formats = stream_formats(&stream);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Floatplane: no stream for this attachment"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut auto: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in meta["textTracks"].as_array().into_iter().flatten() {
        let Some(src) = jstr(t, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        let lang = jstr(t, &["language"]).unwrap_or_else(|| "en".into());
        let target = if t["generated"].as_bool() == Some(true) { &mut auto } else { &mut subtitles };
        target.entry(lang).or_default().push(Subtitle { url: src, ext: "vtt".into(), name: None });
    }
    let ts = jstr(post, &["releaseDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Media {
        title: jstr(&meta, &["title"]).or_else(|| jstr(post, &["title"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Floatplane".into(),
        webpage_url: page.to_string(),
        description: jstr(post, &["text"]).map(|t| clean_html(&t)).filter(|t| !t.is_empty()),
        uploader: jstr(post, &["creator", "title"]),
        uploader_id: jstr(post, &["creator", "id"]),
        channel: jstr(post, &["channel", "title"]),
        channel_id: jstr(post, &["channel", "id"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&meta, &["duration"]),
        like_count: jnum(post, &["likes"]).map(|n| n as u64),
        thumbnail: jstr(&meta, &["thumbnail", "path"]).or_else(|| jstr(post, &["thumbnail", "path"])),
        formats,
        subtitles,
        automatic_captions: auto,
        http_headers: hdrs().iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ..Default::default()
    })
}

async fn post(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (page, item) = split_item(url);
    if !http.has_cookies_for(BASE) {
        return Err(ExtractError::login("Floatplane: posts need a subscriber's session; pass --cookies from a signed-in browser"));
    }
    let (status, p) = http.get_json_status(&format!("{BASE}/api/v3/content/post?id={}", enc(id)), &hdrs()).await?;
    if status == 401 || status == 403 {
        let msg = jstr(&p, &["message"]).unwrap_or_else(|| "access denied".into());
        return Err(ExtractError::login(format!("Floatplane: {msg} (pass --cookies of a subscribed account)")));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Floatplane: the post API answered {status}")));
    }
    if p["metadata"]["hasVideo"].as_bool() != Some(true) && p["metadata"]["hasAudio"].as_bool() != Some(true) {
        return Err(ExtractError::unavailable("Floatplane: this post has no video or audio"));
    }
    let atts: Vec<Value> = ["videoAttachments", "audioAttachments"]
        .iter()
        .flat_map(|k| p[*k].as_array().cloned().unwrap_or_default())
        .filter(|a| a["id"].is_string())
        .collect();
    if let Some(want) = item {
        let a = atts.iter().find(|a| a["id"].as_str() == Some(want.as_str())).ok_or_else(|| ExtractError::unavailable("Floatplane: attachment not in this post"))?;
        return Ok(Extracted::Video(attachment(http, a, &p, &item_link(&page, &want)).await?));
    }
    match atts.len() {
        0 => Err(ExtractError::unavailable("Floatplane: this post has no attachments")),
        1 => {
            let mut m = attachment(http, &atts[0], &p, &page).await?;
            m.title = jstr(&p, &["title"]).unwrap_or(m.title);
            Ok(Extracted::Video(m))
        }
        _ => Ok(Extracted::Playlist(Playlist {
            id: id.to_string(),
            title: jstr(&p, &["title"]).unwrap_or_else(|| id.to_string()),
            extractor: "Floatplane".into(),
            webpage_url: page.clone(),
            uploader: jstr(&p, &["creator", "title"]),
            entries: atts
                .iter()
                .filter_map(|a| {
                    let aid = jstr(a, &["id"])?;
                    Some(Entry { url: item_link(&page, &aid), id: Some(aid), title: jstr(a, &["title"]), duration: jnum(a, &["duration"]), uploader: None })
                })
                .collect(),
        })),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Post(id) => post(http, url, &id).await,
        Page::Channel(creator, channel) => {
            let display = match &channel {
                Some(c) => format!("{creator}/{c}"),
                None => creator.clone(),
            };
            let named = http.get_json(&format!("{BASE}/api/v3/creator/named?creatorURL%5B0%5D={}", enc(&creator)), &hdrs()).await?;
            let cr = named.get(0).ok_or_else(|| ExtractError::unavailable("Floatplane: no such creator"))?;
            let creator_id = jstr(cr, &["id"]).ok_or_else(|| ExtractError::unavailable("Floatplane: no such creator"))?;
            let ch = channel.as_ref().and_then(|c| cr["channels"].as_array()?.iter().find(|x| x["urlname"].as_str() == Some(c)));
            let mut entries = Vec::new();
            for n in 0..500 {
                let mut q = format!("{BASE}/api/v3/content/creator?id={creator_id}&limit={PAGE}&fetchAfter={}", n * PAGE);
                if let Some(cid) = ch.and_then(|c| jstr(c, &["id"])) {
                    q.push_str(&format!("&channel={cid}"));
                }
                let posts = http.get_json(&q, &hdrs()).await?;
                let list = posts.as_array().cloned().unwrap_or_default();
                for p in &list {
                    if let Some(pid) = jstr(p, &["id"]) {
                        entries.push(Entry { url: format!("{BASE}/post/{pid}"), id: Some(pid), title: jstr(p, &["title"]), duration: None, uploader: None });
                    }
                }
                if list.len() < PAGE {
                    break;
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: display,
                title: ch.and_then(|c| jstr(c, &["title"])).or_else(|| jstr(cr, &["title"])).unwrap_or_else(|| creator.clone()),
                extractor: "FloatplaneChannel".into(),
                webpage_url: url.to_string(),
                uploader: jstr(cr, &["title"]),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_delivery() {
        assert!(matches!(page("https://www.floatplane.com/post/2Yf3UedF7C"), Some(Page::Post(p)) if p == "2Yf3UedF7C"));
        assert!(matches!(page("https://beta.floatplane.com/post/j2jqG3JmgJ"), Some(Page::Post(_))));
        assert!(matches!(page("https://www.floatplane.com/channel/linustechtips/home/ltxexpo"), Some(Page::Channel(c, Some(ch))) if c == "linustechtips" && ch == "ltxexpo"));
        assert!(matches!(page("https://beta.floatplane.com/channel/bitwit_ultra/home"), Some(Page::Channel(_, None))));
        assert!(page("https://www.floatplane.com/browse").is_none());
        let s = serde_json::json!({"groups":[{"origins":[{"url":"https://cdn-vod-drm2.floatplane.com"}],"variants":[
            {"name":"1080-avc1","label":"1080p","url":"/Videos/x/1080.mp4/chunk.m3u8?token=t","enabled":true,
             "meta":{"video":{"codec":"avc1.640028","width":1920,"height":1080,"fps":30,"bitrate":{"average":4000000}},"audio":{"codec":"mp4a.40.2","bitrate":{"average":128000}}}}]}]});
        let f = stream_formats(&s);
        assert_eq!(f[0].url, "https://cdn-vod-drm2.floatplane.com/Videos/x/1080.mp4/chunk.m3u8?token=t");
        assert_eq!((f[0].height, f[0].tbr, f[0].abr), (Some(1080), Some(4128.0), Some(128.0)));
        assert_eq!(f[0].protocol, crate::extract::Protocol::M3u8);
    }
}
