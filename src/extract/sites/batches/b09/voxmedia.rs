//! Vox Media sites (The Verge, Vox, SB Nation, Eater, Polygon, Curbed, Racked, Funny or Die, Recode): an article's
//! videos are Volume embeds (`volume.vox-cdn.com/embed/<id>`, Vox's own player: HLS and MP4, or a YouTube video) or
//! YouTube embeds. Older pages list them in `Chorus.VideoContext`/`SBN.VideoLinkset` data; current ones carry the
//! lead video in the page data (`ledeMediaData`) and other embeds in the article body. Every article link on these
//! sites is claimed (as yt-dlp does); one without a video answers "no video".

use super::common::abs;
use crate::extract::util::{date_from_unix, host, html_unescape, jnum, json_after, json_after_re, jstr, meta, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const SITES: &[&str] = &[
    "theverge.com", "vox.com", "sbnation.com", "eater.com", "polygon.com", "curbed.com", "racked.com", "funnyordie.com", "recode.net",
];

/// Vox Media's Volume player hosts (Vox itself now embeds from New York Magazine's instance).
const VOLUME_HOSTS: &[&str] = &["volume.vox-cdn.com", "volume.nymag.com"];

/// The id of a Volume embed link, with the embed link rebuilt on its own host.
fn volume_id(url: &str) -> Option<String> {
    if !VOLUME_HOSTS.contains(&host(url).as_str()) {
        return None;
    }
    match path_parts(url).as_slice() {
        [e, id, ..] if e == "embed" && id.len() == 9 && id.chars().all(|c| c.is_ascii_hexdigit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    volume_id(url).is_some() || (SITES.contains(&host(url).as_str()) && !path_parts(url).is_empty())
}

fn volume_url(id: &str) -> String {
    format!("https://volume.vox-cdn.com/embed/{id}")
}

/// The embed link of Volume video `id` as the page names it (its host differs between brands), else on vox-cdn.
fn volume_link(html: &str, id: &str) -> String {
    let re = Regex::new(&format!(r"\b(volume\.(?:vox-cdn|nymag)\.com)/embed/{}\b", regex::escape(id))).unwrap();
    match re.captures(html) {
        Some(c) => format!("https://{}/embed/{id}", &c[1]),
        None => volume_url(id),
    }
}

fn youtube_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// A provider video (`youtube` or `volume`) as a link.
fn provider_link(kind: &str, id: &str) -> Option<String> {
    match kind {
        "youtube" => Some(youtube_url(id)),
        "volume" => Some(volume_url(id)),
        _ => None,
    }
}

/// The links of an embedded player iframe dx can extract (YouTube, Volume, Vimeo).
fn iframe_link(src: &str) -> Option<String> {
    static YT: OnceLock<Regex> = OnceLock::new();
    let yt = YT.get_or_init(|| Regex::new(r"(?:youtube(?:-nocookie)?\.com/embed/|youtu\.be/)([\w-]{11})").unwrap());
    if let Some(c) = yt.captures(src) {
        return Some(youtube_url(&c[1]));
    }
    let src = abs(src);
    if let Some(id) = volume_id(&src) {
        return Some(format!("https://{}/embed/{id}", host(&src)));
    }
    (host(&src) == "player.vimeo.com").then_some(src)
}

/// The videos an article page holds, in page order.
fn page_videos(html: &str) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let push = |u: String, title: Option<String>, out: &mut Vec<(String, Option<String>)>| {
        if !out.iter().any(|(x, _)| *x == u) {
            out.push((u, title));
        }
    };
    // Older Chorus/SB Nation pages.
    static OLD: OnceLock<[Regex; 3]> = OnceLock::new();
    let old = OLD.get_or_init(|| {
        [
            Regex::new(r"Chorus\.VideoContext\.addVideo\(").unwrap(),
            Regex::new(r"var\s+entry\s*=\s*").unwrap(),
            Regex::new(r"SBN\.VideoLinkset\.entryGroup\(\s*").unwrap(),
        ]
    });
    if let Some(v) = old.iter().find_map(|re| json_after_re(html, re)) {
        let list = match v {
            Value::Array(a) => a,
            o => vec![o],
        };
        for d in &list {
            if let (Some(id), Some(kind)) = (jstr(d, &["provider_video_id"]), jstr(d, &["provider_video_type"])) {
                if let Some(u) = provider_link(&kind, &id) {
                    push(u, jstr(d, &["title"]), &mut out);
                }
            }
        }
    }
    static UUID: OnceLock<Regex> = OnceLock::new();
    let uuid = UUID.get_or_init(|| Regex::new(r#"data-volume-uuid="([^"]+)""#).unwrap());
    if let Some(c) = uuid.captures(html) {
        push(volume_link(html, &c[1]), None, &mut out);
    }
    // Current pages: the lead video in the page data.
    if let Some(lede) = json_after(html, "\"ledeMediaData\":") {
        if let Some(id) = jstr(&lede, &["video", "volumeUuid"]) {
            push(volume_link(html, &id), jstr(&lede, &["video", "title"]), &mut out);
        } else if let Some(h) = jstr(&lede, &["embedHtml"]) {
            if let Some(u) = iframes(&h).into_iter().next() {
                push(u, None, &mut out);
            }
        }
    }
    // Embeds in the article body (script blocks left out: they carry other articles' data).
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    let body = SCRIPT.get_or_init(|| Regex::new(r"(?is)<script\b.*?</script>").unwrap()).replace_all(html, "");
    for u in iframes(&body) {
        push(u, None, &mut out);
    }
    out
}

fn iframes(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?is)<iframe\b[^>]*?\b(?:data-)?src\s*=\s*["']([^"']+)["']"#).unwrap());
    re.captures_iter(html).filter_map(|c| iframe_link(&html_unescape(&c[1]))).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = volume_id(url) {
        let embed = format!("https://{}/embed/{id}", host(url));
        return volume(http, &embed, &id).await;
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let videos = page_videos(&html);
    let display_id = path_parts(&page_url).last().cloned().unwrap_or_default();
    match videos.len() {
        0 => Err(ExtractError::unavailable("Vox Media: no video in this article")),
        1 => Ok(Extracted::Url { url: videos[0].0.clone() }),
        _ => Ok(Extracted::Playlist(Playlist {
            id: display_id.clone(),
            title: meta(&html, &["og:title"]).unwrap_or(display_id),
            extractor: "voxmedia".into(),
            webpage_url: page_url,
            uploader: meta(&html, &["og:site_name"]),
            entries: videos.into_iter().map(|(url, title)| Entry { url, title, ..Default::default() }).collect(),
        })),
    }
}

/// A Volume embed: its own HLS/MP4 (the `chorus` asset), or the YouTube video it plays.
async fn volume(http: &Http, embed: &str, id: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(embed, &[]).await?;
    static SETUP: OnceLock<Regex> = OnceLock::new();
    let setup = json_after_re(&html, SETUP.get_or_init(|| Regex::new(r"\bsetup\s*=\s*").unwrap()))
        .ok_or_else(|| ExtractError::parse("Vox Volume: no player setup in the embed"))?;
    volume_from_setup(&setup, id, &page_url)
}

fn volume_from_setup(setup: &Value, id: &str, page_url: &str) -> Result<Extracted> {
    let ps = if setup["player_setup"].is_object() { &setup["player_setup"] } else { setup };
    let video = &ps["video"];
    let fm = &video["formatted_metadata"];
    let asset = &setup["embed_assets"]["chorus"];
    let mut formats = Vec::new();
    if let Some(u) = jstr(asset, &["hls_url"]) {
        formats.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(asset, &["mp4_url"]) {
        static TBR: OnceLock<Regex> = OnceLock::new();
        let tbr = TBR.get_or_init(|| Regex::new(r"-(\d+)k\.").unwrap()).captures(&u).map(|c| c[1].to_string());
        let mut f = Format::http(&tbr.as_ref().map(|t| format!("http-{t}")).unwrap_or("http".into()), &u, "mp4");
        f.tbr = tbr.and_then(|t| t.parse().ok());
        formats.push(f);
    }
    if formats.is_empty() {
        if let Some(yt) = jstr(video, &["youtube_id"]) {
            return Ok(Extracted::Url { url: youtube_url(&yt) });
        }
        if jstr(video, &["brightcove_id"]).is_some() {
            return Err(ExtractError::new("UNSUPPORTED_URL", "Vox Volume: Brightcove-hosted Volume videos are not supported (as in yt-dlp)"));
        }
        return Err(ExtractError::unavailable("Vox Volume: no video in this embed"));
    }
    let ts = jstr(fm, &["video_publish_date"]).and_then(|d| unix_from_iso(&d.replace(" UTC", "Z")));
    let thumb = jstr(fm, &["thumbnail"]).or_else(|| jstr(video, &["brightcove_thumbnail"]));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(ps, &["title"]).or_else(|| jstr(video, &["title_short"])).unwrap_or_else(|| id.to_string()),
        extractor: "voxmedia:volume".into(),
        webpage_url: page_url.to_string(),
        description: jstr(video, &["description_long"]).or_else(|| jstr(video, &["description_short"])),
        duration: jnum(asset, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches("http://www.theverge.com/2014/6/27/5849272/material-world-how-google-discovered-what-software-is-made-of"));
        assert!(matches("https://www.vox.com/videos/514854/us-military-santa-tracker-norad"));
        assert!(matches("http://www.sbnation.com/college-football-recruiting/2015/2/3/7970291/national-signing-day"));
        assert!(matches("https://volume.vox-cdn.com/embed/eaf2d65f7"));
        assert!(!matches("https://www.theverge.com/"));
        assert!(!matches("https://volume.vox-cdn.com/embed/xyz"));
        assert!(matches("https://volume.nymag.com/embed/f8b80d319?autoplay=false"));
        assert_eq!(volume_link(r#""contentUrl":"https://volume.nymag.com/embed/f8b80d319?x=1""#, "f8b80d319"), "https://volume.nymag.com/embed/f8b80d319");
        assert_eq!(volume_link("", "f8b80d319"), volume_url("f8b80d319"));
        assert!(!matches("https://www.example.com/a/b"));
    }

    #[test]
    fn page_data() {
        let old = r#"<script>Chorus.VideoContext.addVideo([{"provider_video_id":"FcNHTJU1ufM","provider_video_type":"youtube","title":"Robot"}]);</script>"#;
        assert_eq!(page_videos(old), vec![(youtube_url("FcNHTJU1ufM"), Some("Robot".into()))]);
        let lede = r#"<script>{"ledeMediaData":{"__typename":"LedeMediaVideoType","video":{"volumeUuid":"f8b80d319","title":"NORAD"}}}</script>"#;
        assert_eq!(page_videos(lede), vec![(volume_url("f8b80d319"), Some("NORAD".into()))]);
        let embed = r#"<script>{"ledeMediaData":{"__typename":"LedeMediaEmbedType","embedHtml":"<div><iframe src=\"https://www.youtube.com/embed/vdXiYcbouT0?rel=0\"></iframe></div>"}}</script>"#;
        assert_eq!(page_videos(embed)[0].0, youtube_url("vdXiYcbouT0"));
        let body = r#"<script>{"other":"<iframe src=\"//www.youtube.com/embed/AAAAAAAAAAA\">"}</script><p><iframe class="x" data-src="//www.youtube.com/embed/Q8TXgCzxEnw" height="476"></iframe></p>"#;
        assert_eq!(page_videos(body), vec![(youtube_url("Q8TXgCzxEnw"), None)]);
    }

    #[test]
    fn volume_setup() {
        let s = serde_json::json!({"player_setup": {"title": "T", "video": {"youtube_id": "JGbthoUOlVQ"}}, "embed_assets": {"youtube": {}}});
        assert!(matches!(volume_from_setup(&s, "eaf2d65f7", "u"), Ok(Extracted::Url { url }) if url == youtube_url("JGbthoUOlVQ")));
        let s = serde_json::json!({"player_setup": {"title": "T", "video": {"formatted_metadata": {"video_publish_date": "2015-09-15 16:00:00 UTC"}}},
            "embed_assets": {"chorus": {"hls_url": "https://a/x.m3u8", "mp4_url": "https://a/x-1500k.mp4", "duration": 285}}});
        let Ok(Extracted::Video(m)) = volume_from_setup(&s, "22986359b", "u") else { panic!() };
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].format_id, "http-1500");
        assert_eq!(m.upload_date.as_deref(), Some("20150915"));
        assert_eq!(m.duration, Some(285.0));
    }
}
