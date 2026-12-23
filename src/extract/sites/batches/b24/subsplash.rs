//! Subsplash church media: a media item (`subsplash.com/u/<app>/media/d/<code>-<slug>`, `subsplash.com/<app>/vid/mi/+<code>`,
//! `<app>.subspla.sh/<code>`) and a media series as a list (`subsplash.com/<app>/media/ms/+<code>`,
//! `.../our-videos/ms/+<code>`). The core API wants the guest token the app's `/api/session` hands every visitor.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const API: &str = "https://core.subsplash.com/media/v1";
const PAGE: usize = 15;

#[derive(Debug, PartialEq)]
enum Kind {
    /// (app path if known, short code)
    Item(Option<String>, String),
    /// (app path, series short code)
    Series(String, String),
}

fn word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    if h == "subspla.sh" || h.ends_with(".subspla.sh") {
        return match p.as_slice() {
            [code] if word(code) => Some(Kind::Item(None, code.to_string())),
            _ => None,
        };
    }
    if h != "subsplash.com" {
        return None;
    }
    let rest: &[&str] = p.strip_prefix(&["u"]).unwrap_or(&p);
    match rest {
        [app, _, "d", code_slug, ..] => {
            let code: String = code_slug.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            word(&code).then(|| Kind::Item(Some(app.to_string()), code))
        }
        [app, _, "mi", code, ..] => code.strip_prefix('+').filter(|c| word(c)).map(|c| Kind::Item(Some(app.to_string()), c.to_string())),
        [app, "our-videos" | "media", "ms", code, ..] => {
            code.strip_prefix('+').filter(|c| word(c)).map(|c| Kind::Series(app.to_string(), c.to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The visitor ("guest") API token: from `--cookies` when they carry one, else from the app's session endpoint.
async fn token(http: &Http, app: &str) -> Result<String> {
    let from_cookie = |c: &str| {
        c.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("ss-token-guest=")).map(str::to_string).filter(|t| !t.is_empty())
    };
    let base = format!("https://subsplash.com/u/{app}/");
    if let Some(t) = http.cookie_header(&base).as_deref().and_then(from_cookie) {
        return Ok(t);
    }
    let (_, _, cookies) = http.get_with_cookies(&format!("https://subsplash.com/u/{app}/api/session"), &[]).await?;
    cookies
        .iter()
        .find_map(|c| c.strip_prefix("ss-token-guest=").map(str::to_string))
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ExtractError::parse("Subsplash: the site handed out no guest token"))
}

fn media(d: &Value, code: &str, page: &str) -> Media {
    let v = &d["_embedded"]["video"]["_embedded"];
    let mut formats = Vec::new();
    if let Some(m3u8) = jstr(v, &["playlists", "0", "_links", "related", "href"]) {
        formats.push(Format::hls("hls", &m3u8));
    }
    if let Some(o) = v["video-outputs"].as_array().into_iter().flatten().find(|o| jstr(o, &["_links", "related", "href"]).is_some()) {
        let mut f = Format::http("direct", &jstr(o, &["_links", "related", "href"]).unwrap_or_default(), "mp4");
        f.height = ju64(o, &["height"]).map(|n| n as u32);
        f.width = ju64(o, &["width"]).map(|n| n as u32);
        f.filesize = ju64(o, &["file_size"]);
        f.preference = Some(1);
        formats.push(f);
    }
    let ts = jstr(d, &["date"]).and_then(|t| unix_from_iso(&t));
    Media {
        id: code.to_string(),
        title: jstr(d, &["title"]).unwrap_or_else(|| code.to_string()),
        extractor: "Subsplash".into(),
        webpage_url: page.to_string(),
        description: jstr(d, &["summary_text"]).filter(|s| !s.is_empty()),
        duration: jnum(d, &["_embedded", "video", "duration"]).map(|ms| (ms / 1000.0).round()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(d, &["speaker"]).filter(|s| !s.is_empty()),
        thumbnail: jstr(d, &["_embedded", "images", "0", "_links", "related", "href"]),
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    match k {
        Kind::Item(app, code) => {
            let app = match app {
                Some(a) => a,
                // A short link: its redirect names the app.
                None => {
                    let (fin, _) = http.get_text(url, &[]).await?;
                    match kind(&fin) {
                        Some(Kind::Item(Some(a), _)) => a,
                        _ => return Err(ExtractError::unavailable("Subsplash: the short link leads to no media item")),
                    }
                }
            };
            let tok = format!("Bearer {}", token(http, &app).await?);
            let api = format!(
                "{API}/media-items?filter%5Bshort_code%5D={}&include={}",
                enc(&code),
                enc("images,audio.audio-outputs,audio.video,video.video-outputs,video.playlists,document,broadcast")
            );
            let d = http.get_json(&api, &[("Authorization", &tok)]).await?;
            let item = d["_embedded"]["media-items"]
                .as_array()
                .and_then(|a| a.first())
                .ok_or_else(|| ExtractError::unavailable("Subsplash: no such media item"))?;
            let m = media(item, &code, url);
            if m.formats.is_empty() {
                return Err(ExtractError::unavailable("Subsplash: this media item has no video"));
            }
            Ok(Extracted::Video(m))
        }
        Kind::Series(app, code) => {
            let tok = format!("Bearer {}", token(http, &app).await?);
            let h = [("Authorization", tok.as_str())];
            let s = http.get_json(&format!("{API}/media-series?filter%5Bshort_code%5D={}", enc(&code)), &h).await?;
            let s = s["_embedded"]["media-series"].as_array().and_then(|a| a.first()).cloned().ok_or_else(|| ExtractError::unavailable("Subsplash: no such series"))?;
            let sid = jstr(&s, &["id"]).ok_or_else(|| ExtractError::parse("Subsplash: series without id"))?;
            let count = ju64(&s, &["media_items_count"]).unwrap_or(0) as usize;
            let mut entries = Vec::new();
            for page in 1..=count.div_ceil(PAGE).min(200) {
                let api = format!(
                    "{API}/media-items?filter%5Bbroadcast.status%7Cbroadcast.status%5D=null%7Con-demand&filter%5Bmedia_series%5D={sid}&filter%5Bstatus%5D=published&page%5Bnumber%5D={page}&page%5Bsize%5D={PAGE}&sort=-position"
                );
                let d = http.get_json(&api, &h).await?;
                for it in d["_embedded"]["media-items"].as_array().into_iter().flatten() {
                    let Some(c) = jstr(it, &["short_code"]) else { continue };
                    entries.push(Entry {
                        url: format!("https://subsplash.com/u/{app}/media/d/{c}"),
                        title: jstr(it, &["title"]),
                        id: Some(c),
                        ..Default::default()
                    });
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: code.clone(),
                title: jstr(&s, &["title"]).unwrap_or(code),
                extractor: "subsplash:playlist".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(a: Option<&str>, c: &str) -> Option<Kind> {
        Some(Kind::Item(a.map(str::to_string), c.into()))
    }

    #[test]
    fn links() {
        assert_eq!(kind("https://subsplash.com/u/skywatchtv/media/d/5whnx5s-the-grand-delusion-taking-place-right-now"), item(Some("skywatchtv"), "5whnx5s"));
        assert_eq!(kind("https://subsplash.com/laiglesiadelcentro/vid/mi/+ecb6a6b?autoplay=true"), item(Some("laiglesiadelcentro"), "ecb6a6b"));
        assert_eq!(kind("https://prophecywatchers.subspla.sh/8gps8cx"), item(None, "8gps8cx"));
        assert_eq!(kind("https://subsplash.com/skywatchtv/our-videos/ms/+dbyjzp8"), Some(Kind::Series("skywatchtv".into(), "dbyjzp8".into())));
        assert_eq!(kind("https://subsplash.com/prophecywatchers/media/ms/+n42mr48"), Some(Kind::Series("prophecywatchers".into(), "n42mr48".into())));
        assert_eq!(kind("https://subsplash.com/"), None);
        assert_eq!(kind("https://subsplash.com/u/skywatchtv"), None);
    }

    #[test]
    fn parse() {
        let d = serde_json::json!({"title": "T", "date": "2024-09-01T00:00:00Z", "_embedded": {"video": {"duration": 1710015,
            "_embedded": {"playlists": [{"_links": {"related": {"href": "https://cdn/p.m3u8"}}}],
            "video-outputs": [{"height": 1080, "width": 1920, "_links": {"related": {"href": "https://cdn/vid"}}}]}}}});
        let m = media(&d, "5whnx5s", "https://p");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.duration, Some(1710.0));
        assert_eq!(m.formats[1].height, Some(1080));
        assert_eq!(m.upload_date.as_deref(), Some("20240901"));
    }
}
