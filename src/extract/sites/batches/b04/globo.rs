//! Globo (Globoplay `globoplay.globo.com/v/<id>`, and the videos of g1, ge, gshow and the other `*.globo.com`
//! sites): Globo's playback API opens a video session that gives the HLS (or DASH) link and the video's details.
//! Globoplay subscriber videos answer `LOGIN_REQUIRED` unless `--cookies` carry a Globo sign-in (its `GLBID`
//! cookie); Widevine-only videos `DRM_PROTECTED`; videos fenced to Brazil `GEO_BLOCKED`. Article pages are playlists
//! of the videos they embed.

use crate::extract::util::{html_unescape, jnum, jstr, meta, path_parts, unix_from_iso, date_from_unix};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(?:globo:|https?://[^/?#]+?\.globo\.com/(?:[^/?#]+/))(\d{7,})(?:[/?#]|$)").unwrap());
    re.captures(url).map(|c| c[1].to_string())
}

fn is_article(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    let h = u.host_str().unwrap_or("").to_ascii_lowercase();
    h.ends_with(".globo.com") && !h.starts_with("globoplay") && !path_parts(url).is_empty()
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || is_article(url)
}

/// A random v4 UUID for the session (`vsid`).
fn uuid4() -> String {
    let mut b = [0u8; 16];
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut x = seed as u64 ^ 0x9e37_79b9_7f4a_7c15 ^ (std::process::id() as u64) << 17;
    for byte in b.iter_mut() {
        // xorshift64*
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *byte = (x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// The value of cookie `name` in a `Cookie` header.
fn cookie_value(header: &str, name: &str) -> Option<String> {
    header.split(';').filter_map(|kv| kv.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
}

fn session_error(status: u16, body: &Value) -> ExtractError {
    let code = jstr(body, &["code"]).unwrap_or_default();
    let reason = jstr(body, &["reason"]).filter(|r| !r.is_empty());
    if code.contains("login") || code.contains("unauthorized") || code.contains("subscri") || status == 401 {
        return ExtractError::login("Globo: this video is for Globoplay subscribers; pass --cookies from a signed-in browser");
    }
    if code.contains("geo") || code.contains("location") || code.contains("country") {
        return ExtractError::new("GEO_BLOCKED", "Globo: this video is only available in Brazil");
    }
    ExtractError::unavailable(format!("Globo: {}", reason.unwrap_or(if code.is_empty() { format!("the player answered {status}") } else { code })))
}

fn media_from(session: &Value, id: &str, page_url: &str) -> Result<Media> {
    if session.pointer("/resource/drm_protection_enabled").and_then(Value::as_bool) == Some(true) {
        return Err(ExtractError::drm("Globo"));
    }
    let src = session.pointer("/sources/0").ok_or_else(|| ExtractError::unavailable("Globo: no stream for this video"))?;
    let u = jstr(src, &["url"]).filter(|u| u.starts_with("http")).ok_or_else(|| ExtractError::unavailable("Globo: no stream for this video"))?;
    let path = u.split(['?', '#']).next().unwrap_or(&u);
    let formats = vec![if path.ends_with(".mpd") { Format::dash("dash", &u) } else { Format::hls("hls", &u) }];
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    if let Some(text) = src["text"].as_object() {
        for t in text.values() {
            for kind in ["caption", "subtitle"] {
                if let Some(s) = jstr(t, &[kind, "srt", "url"]).filter(|s| s.starts_with("http")) {
                    subtitles.entry("pt-BR".into()).or_default().push(Subtitle { url: s, ext: "srt".into(), name: None });
                }
            }
        }
    }
    let md = &session["metadata"];
    let ts = jstr(md, &["exhibited_at"]).or_else(|| jstr(md, &["created_at"])).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(session, &["thumbs_url"]).filter(|t| t.starts_with("http") && !t.contains('{'));
    Ok(Media {
        id: id.to_string(),
        title: jstr(md, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Globo".into(),
        webpage_url: jstr(md, &["url_for_consumption"]).unwrap_or_else(|| page_url.to_string()),
        description: jstr(md, &["description"]).filter(|d| !d.is_empty()),
        duration: jnum(md, &["duration"]).map(|d| d / 1000.0).filter(|d| *d > 0.0),
        uploader: jstr(md, &["program"]),
        uploader_id: jnum(md, &["program_id"]).map(|n| (n as u64).to_string()),
        channel: jstr(md, &["channel"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    })
}

async fn video(http: &Http, id: &str, page_url: &str) -> Result<Extracted> {
    let mut body = json!({
        "player_type": "mirakulo_8k_hdr",
        "video_id": id,
        "quality": "max",
        "content_protection": "widevine",
        "vsid": uuid4(),
        "consumption": "streaming",
        "capabilities": {"low_latency": true},
        "tz": "-03:00",
        "version": 1,
    });
    if let Some(glbid) = http.cookie_header("https://globo.com/").and_then(|c| cookie_value(&c, "GLBID")) {
        body["Authorization"] = json!(format!("Bearer {glbid}"));
    }
    let api = "https://playback.video.globo.com/v4/video-session";
    let r = http
        .client()
        .post(api)
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("{api}: {e}")))?;
    let status = r.status().as_u16();
    let text = r.text().await.map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status >= 400 || v.get("sources").is_none() {
        return Err(session_error(status, &v));
    }
    Ok(Extracted::Video(media_from(&v, id, page_url)?))
}

/// The video ids an article embeds, in page order.
fn article_ids(html: &str) -> Vec<String> {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            r#"\bdata-video-id=["'](\d{7,})["']"#,
            r#"\bdata-player-videosids=["'](\d{7,})["']"#,
            r#"\bvideosIDs\s*:\s*["']?(\d{7,})"#,
            r#"\bdata-id=["'](\d{7,})["']"#,
            r#"<div[^>]+\bid=["'](\d{7,})["']"#,
            r#"<bs-player[^>]+\bvideoid=["'](\d{8,})["']"#,
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    let mut out: Vec<String> = Vec::new();
    for r in res {
        for c in r.captures_iter(html) {
            if !out.contains(&c[1].to_string()) {
                out.push(c[1].to_string());
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = video_id(url) {
        return video(http, &id, url).await;
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let ids = article_ids(&html);
    let display = path_parts(&page_url).last().map(|s| s.trim_end_matches(".ghtml").trim_end_matches(".html").to_string()).unwrap_or_default();
    Ok(Extracted::Playlist(Playlist {
        id: display,
        title: meta(&html, &["og:title"]).map(|t| html_unescape(t.trim())).unwrap_or_else(|| "Globo".into()),
        extractor: "GloboArticle".into(),
        webpage_url: page_url,
        uploader: None,
        entries: ids.into_iter().map(|id| Entry { url: format!("https://globoplay.globo.com/v/{id}/"), id: Some(id), ..Default::default() }).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://globoplay.globo.com/v/3607726/").as_deref(), Some("3607726"));
        assert_eq!(video_id("globo:8013907").as_deref(), Some("8013907"));
        assert!(video_id("https://ge.globo.com/video/ta-na-area-como-foi-assistir-ao-jogo-do-palmeiras-que-a-globo-nao-passou-10287094.ghtml").is_none());
        assert!(matches("https://ge.globo.com/video/ta-na-area-como-foi-assistir-ao-jogo-do-palmeiras-que-a-globo-nao-passou-10287094.ghtml"));
        assert!(matches("http://g1.globo.com/jornal-nacional/noticia/2014/09/novidade-na-fiscalizacao-de-bagagem-pela-receita-provoca-discussoes.html"));
        assert!(matches("http://oglobo.globo.com/rio/a-amizade-entre-um-entregador-de-farmacia-um-piano-19946271"));
        assert!(!matches("https://globoplay.globo.com/"));
        assert!(!matches("https://example.com/v/3607726/"));
        let u = uuid4();
        assert_eq!((u.len(), &u[14..15]), (36, "4"));
        assert_eq!(cookie_value("a=1; GLBID=abc; b=2", "GLBID").as_deref(), Some("abc"));
    }

    #[test]
    fn sessions_and_articles() {
        let s = json!({"sources": [{"url": "https://vod/x/3607726-por.m3u8", "text": {"por": {"caption": {"srt": {"url": "https://vod/c.srt"}}}}}],
            "resource": {"drm_protection_enabled": false},
            "metadata": {"title": "Mercedes-Benz GLA", "duration": 103204, "program": "G1 ao vivo", "program_id": 4209, "exhibited_at": "2014-09-04"}});
        let m = media_from(&s, "3607726", "u").unwrap();
        assert_eq!((m.duration, m.uploader_id.as_deref(), m.upload_date.as_deref()), (Some(103.204), Some("4209"), Some("20140904")));
        assert_eq!(m.subtitles["pt-BR"][0].ext, "srt");
        let drm = json!({"sources": [{"url": "https://x/a.mpd"}], "resource": {"drm_protection_enabled": true}});
        assert_eq!(media_from(&drm, "1", "u").unwrap_err().code, "DRM_PROTECTED");
        assert_eq!(session_error(401, &json!({"code": "login-required"})).code, "LOGIN_REQUIRED");
        let html = r#"<div data-video-id="6922422"></div><bs-player videoid="10287094"></bs-player><div data-video-id="6922422">"#;
        assert_eq!(article_ids(html), vec!["6922422".to_string(), "10287094".to_string()]);
    }
}
