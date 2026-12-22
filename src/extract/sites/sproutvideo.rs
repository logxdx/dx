//! SproutVideo (`videos.sproutvideo.com/embed/<id>/<token>`, and `<account>.vids.io/videos/<id>/<slug>` pages):
//! the player's base64 `dat` blob. The HLS stream signs each kind of request with its own CloudFront policy (`m` for
//! playlists, `t` for segments, `k` for keys), which rides on the format as `playlist_query`, `segment_query` and
//! `key_query`, as yt-dlp's `extra_param_to_segment_url`/`extra_param_to_key_url`. The MP4 files the owner allowed
//! downloading are offered too. Pages with a SproutVideo iframe are sent here by `generic` with the page as Referer
//! (embeds are often limited to their site).

use crate::extract::util::{base64_decode, host, html_unescape, jnum, jstr, path_parts, smuggle_referer, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    embed_id(url).is_some() || vids_io(url)
}

fn embed_id(url: &str) -> Option<String> {
    if host(url) != "videos.sproutvideo.com" {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("embed") || p.len() < 3 {
        return None;
    }
    p.get(1).filter(|i| i.chars().all(|c| c.is_ascii_hexdigit())).cloned()
}

fn vids_io(url: &str) -> bool {
    let h = host(url);
    let p = path_parts(url);
    h.ends_with(".vids.io") && p.first().map(String::as_str) == Some("videos") && p.len() >= 2
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// The player's data blob.
fn player_data(html: &str) -> Option<Value> {
    static DAT: OnceLock<Regex> = OnceLock::new();
    let c = re(&DAT, r#"(?:window\.|(?:var|const|let)\s+)(?:dat|(?:player|video)Info|)\s*=\s*["']([A-Za-z0-9+/=]+)["'];"#).captures(html)?;
    serde_json::from_slice(&base64_decode(&c[1])?).ok()
}

/// The embed iframe on a vids.io page.
fn embed_in_page(html: &str) -> Option<String> {
    static IFRAME: OnceLock<Regex> = OnceLock::new();
    re(&IFRAME, r#"(?:https?:)?//videos\.sproutvideo\.com/embed/[0-9a-f]+/[0-9a-f]+[^"'\s<>]*"#)
        .find(html)
        .map(|m| crate::extract::util::abs_url(&html_unescape(m.as_str())))
}

const QUALITIES: &[&str] = &["sd", "hd", "uhd", "source"];

fn download_formats(d: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (k, v) in d["downloads"].as_object().into_iter().flatten() {
        let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
        let mut f = Format::http(k, u, "mp4");
        f.preference = Some(QUALITIES.iter().position(|q| q == k).map(|i| i as i32).unwrap_or(0));
        if d.get("has_audio").and_then(Value::as_bool) == Some(false) {
            f.acodec = Some("none".into());
        }
        out.push(f);
    }
    out
}

/// The query string of one of the player's CloudFront policies (`m`, `t` or `k`) plus its session id.
fn policy_qs(d: &Value, key: &str) -> Option<String> {
    let sig = d["signatures"][key].as_object()?;
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in sig {
        let v = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        q.append_pair(k.strip_prefix("CloudFront-").unwrap_or(k), &v);
    }
    if let Some(sid) = d["sessionID"].as_str() {
        q.append_pair("sessionID", sid);
    }
    Some(q.finish())
}

/// The signed HLS master, when the player offers HLS.
fn hls_format(d: &Value) -> Option<Format> {
    if !d["hls"].as_bool().unwrap_or(false) {
        return None;
    }
    let (base, user, video) = (d["base"].as_str()?, d["s3_user_hash"].as_str()?, d["s3_video_hash"].as_str()?);
    let m = policy_qs(d, "m")?;
    let mut f = Format::hls("hls", &format!("https://{base}.videos.sproutvideo.com/{user}/{video}/video/index.m3u8?{m}"));
    f.playlist_query = Some(m);
    f.segment_query = policy_qs(d, "t");
    f.key_query = policy_qs(d, "k");
    Some(f)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    if embed_id(&url).is_none() {
        let (page_url, html) = http.get_text(&url, &[]).await.map_err(|e| {
            if e.code == "HTTP_FORBIDDEN" {
                ExtractError::login("SproutVideo: this video is password-protected")
            } else {
                e
            }
        })?;
        let e = embed_in_page(&html).ok_or_else(|| ExtractError::unavailable("SproutVideo: no player on this page"))?;
        return Ok(Extracted::Url { url: smuggle_referer(&e, &page_url) });
    }
    let id = embed_id(&url).unwrap_or_default();
    let mut h: Vec<(&str, &str)> = Vec::new();
    if let Some(r) = &embedder {
        h.push(("Referer", r));
    }
    let (_, html) = http.get_text(&url, &h).await?;
    let d = player_data(&html).ok_or_else(|| {
        if html.contains("password") {
            ExtractError::login("SproutVideo: this video is password-protected")
        } else {
            ExtractError::unavailable("SproutVideo: no player data (removed, or limited to the site that embeds it)")
        }
    })?;
    if jstr(&d, &["videoUid"]).as_deref() != Some(id.as_str()) {
        return Err(ExtractError::unavailable("SproutVideo answered with another video's data (embed limited to its site?)"));
    }
    let mut formats = download_formats(&d);
    formats.extend(hls_format(&d));
    if formats.is_empty() {
        return Err(ExtractError::unavailable("SproutVideo: the player offers no stream and no download"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in d["subtitleData"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]) else { continue };
        subtitles.entry(jstr(s, &["srclang"]).unwrap_or_else(|| "en".into())).or_default().push(Subtitle { url: src, ext: "vtt".into(), name: jstr(s, &["label"]) });
    }
    let thumb = jstr(&d, &["posterframe_url"]);
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), url.clone());
    headers.insert("Origin".to_string(), "https://videos.sproutvideo.com".to_string());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["title"]).unwrap_or_else(|| id.clone()),
        extractor: "sproutvideo".into(),
        webpage_url: url.clone(),
        duration: jnum(&d, &["duration"]),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        subtitles,
        http_headers: headers,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn signed_hls() {
        let d = json!({
            "hls": true, "base": "cdn", "s3_user_hash": "u1", "s3_video_hash": "v1", "sessionID": "s 1",
            "signatures": {
                "m": {"CloudFront-Policy": "pm", "CloudFront-Signature": "sm", "CloudFront-Key-Pair-Id": "K"},
                "t": {"CloudFront-Policy": "pt", "CloudFront-Signature": "s/t+", "CloudFront-Key-Pair-Id": "K"},
                "k": {"CloudFront-Policy": "pk", "CloudFront-Signature": "sk", "CloudFront-Key-Pair-Id": "K"}
            }
        });
        let f = hls_format(&d).unwrap();
        assert!(f.url.starts_with("https://cdn.videos.sproutvideo.com/u1/v1/video/index.m3u8?"));
        assert!(f.url.contains("Policy=pm") && f.url.contains("sessionID=s+1"));
        assert_eq!(f.segment_query.as_deref(), Some("Key-Pair-Id=K&Policy=pt&Signature=s%2Ft%2B&sessionID=s+1"));
        assert!(f.key_query.as_deref().unwrap().contains("Policy=pk"));
        assert_eq!(f.playlist_query.as_deref().map(|q| q.contains("Policy=pm")), Some(true));
        assert!(hls_format(&json!({"hls": false})).is_none());
    }

    #[test]
    fn links_and_data() {
        assert_eq!(embed_id("https://videos.sproutvideo.com/embed/4c9dddb01910e3c9c4/0fc24387c4f24ee3").as_deref(), Some("4c9dddb01910e3c9c4"));
        assert!(matches("https://how-to-video.vids.io/videos/799cd8b11c10efc1f0/how-to-video-live-streaming"));
        assert!(!matches("https://sproutvideo.com/pricing"));
        // {"videoUid":"ab12","title":"T"}
        let html = r#"<script>var dat = 'eyJ2aWRlb1VpZCI6ImFiMTIiLCJ0aXRsZSI6IlQifQ==';</script>"#;
        assert_eq!(jstr(&player_data(html).unwrap(), &["title"]).as_deref(), Some("T"));
        let page = r#"<iframe src="//videos.sproutvideo.com/embed/799cd8b11c10efc1f0/39d4a5e6bfbdd2b7?type=hd"></iframe>"#;
        assert_eq!(embed_in_page(page).as_deref(), Some("https://videos.sproutvideo.com/embed/799cd8b11c10efc1f0/39d4a5e6bfbdd2b7?type=hd"));
        let f = download_formats(&json!({"downloads":{"sd":"https://d/sd.mp4","hd":false,"source":"https://d/src.mp4"}}));
        assert_eq!(f.len(), 2);
        assert!(f.iter().any(|f| f.format_id == "source" && f.preference == Some(3)));
    }
}
