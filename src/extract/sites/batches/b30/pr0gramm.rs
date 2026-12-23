//! pr0gramm (`pr0gramm.com/<section...>/<item id>`, e.g. `/new/video/5466437`, `/top/5895149`, `/static/5466437`,
//! `/new/3052805:comment28391322`): the items API (`api/items/get`) gives the video file (or its variants),
//! subtitles and votes; `api/items/info` the tags. The API now wants a signed-in session even for safe-for-work items,
//! and NSFW/NSFL items a verified account: pass `--cookies` from a signed-in browser, otherwise LOGIN_REQUIRED.

use crate::extract::util::{date_from_unix, mime_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

const BASE: &str = "https://pr0gramm.com";

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str()? != "pr0gramm.com" {
        return None;
    }
    // `(?:[^/?#]+/)+(?P<id>\d+)(?:[/?#:]|$)`: at least one section before the digits.
    let path = u.path().trim_start_matches('/');
    let segs: Vec<&str> = path.split('/').collect();
    for (i, s) in segs.iter().enumerate().skip(1) {
        if segs[..i].iter().any(|p| p.is_empty()) {
            break;
        }
        let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && (digits.len() == s.len() || s[digits.len()..].starts_with(':')) {
            return Some(digits);
        }
    }
    None
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The content flags to ask for: what the session in the cookies may see (sfw + pol; nsfw when signed in;
/// nsfl + nsfp when verified).
fn flags(cookie_header: Option<&str>) -> u32 {
    let mut flags = 0b10001;
    let Some(c) = cookie_header else { return flags };
    let get = |name: &str| c.split(';').map(str::trim).find_map(|kv| kv.strip_prefix(name).and_then(|v| v.strip_prefix('=')));
    if get("pp").is_some() {
        flags |= 0b01000;
        let verified = get("me")
            .and_then(|v| url::form_urlencoded::parse(format!("x={v}").as_bytes()).next().map(|(_, v)| v.into_owned()))
            .and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .is_some_and(|me| me["verified"].as_bool() == Some(true) || me["verified"].as_u64() == Some(1));
        if verified {
            flags |= 0b00110;
        }
    }
    flags
}

/// The error an API answer stands for.
fn api_error(d: &Value, signed_in: bool) -> Option<ExtractError> {
    let err = d["error"].as_str()?;
    Some(match err {
        "nsfwRequired" | "nsflRequired" | "nsfpRequired" | "verificationRequired" if !signed_in => {
            ExtractError::login("pr0gramm: this item needs a signed-in account (pass --cookies)")
        }
        "nsfwRequired" | "nsflRequired" | "nsfpRequired" | "verificationRequired" => {
            ExtractError::login(format!("pr0gramm: an unverified account cannot open NSFW/NSFL items ({err})"))
        }
        "forbidden" if !signed_in => ExtractError::login("pr0gramm: the API wants a signed-in session (pass --cookies from a signed-in browser)"),
        _ => ExtractError::unavailable(format!("pr0gramm: {}", d["msg"].as_str().unwrap_or(err))),
    })
}

fn formats(item: &Value) -> Vec<Format> {
    let src = |p: &str| url_join("https://img.pr0gramm.com/", p);
    let variants = item["variants"].as_array().filter(|v| !v.is_empty());
    if let Some(vs) = variants {
        return vs
            .iter()
            .filter_map(|v| {
                let path = v["path"].as_str()?;
                let ext = v["mimeType"].as_str().and_then(mime_ext).unwrap_or("mp4");
                let mut f = Format::http(v["name"].as_str().unwrap_or("video"), &src(path), ext);
                f.vcodec = v["codec"].as_str().map(str::to_string);
                f.width = v["width"].as_u64().map(|n| n as u32);
                f.height = v["height"].as_u64().map(|n| n as u32);
                f.tbr = v["bitRate"].as_f64();
                f.filesize = v["fileSize"].as_u64();
                Some(f)
            })
            .collect();
    }
    let Some(image) = item["image"].as_str() else { return Vec::new() };
    let mut f = Format::http("mp4", &src(image), "mp4");
    f.width = item["width"].as_u64().map(|n| n as u32);
    f.height = item["height"].as_u64().map(|n| n as u32);
    vec![f]
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let cookies = http.cookie_header(BASE);
    let signed_in = cookies.as_deref().is_some_and(|c| c.split(';').any(|kv| kv.trim().starts_with("pp=")));
    let api = format!("{BASE}/api/items/get?id={id}&flags={}", flags(cookies.as_deref()));
    let (_, d) = http.get_json_status(&api, &[]).await?;
    if let Some(e) = api_error(&d, signed_in) {
        return Err(e);
    }
    let item = d["items"][0].clone();
    if !item.is_object() {
        return Err(ExtractError::unavailable(format!("pr0gramm: item {id} not found")));
    }
    if !item["image"].as_str().is_some_and(|i| i.ends_with("mp4")) {
        return Err(ExtractError::unavailable(format!("pr0gramm: item {id} is not a video")));
    }
    let mut tags: Vec<(f64, String)> = Vec::new();
    if let Ok((_, info)) = http.get_json_status(&format!("{BASE}/api/items/info?itemId={id}"), &[]).await {
        for t in info["tags"].as_array().into_iter().flatten() {
            if let Some(name) = t["tag"].as_str() {
                tags.push((t["confidence"].as_f64().unwrap_or(0.0), name.to_string()));
            }
        }
    }
    tags.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in item["subtitles"].as_array().into_iter().flatten() {
        let (Some(lang), Some(path)) = (s["language"].as_str(), s["path"].as_str()) else { continue };
        subtitles.entry(lang.to_string()).or_default().push(Subtitle {
            url: url_join("https://img.pr0gramm.com/", path),
            ext: "vtt".into(),
            name: s["label"].as_str().map(str::to_string),
        });
    }
    let user = item["user"].as_str().map(str::to_string);
    let ts = item["created"].as_i64();
    let flags = item["flags"].as_u64().unwrap_or(0);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: format!("pr0gramm-{id} by {}", user.as_deref().unwrap_or("None")),
        extractor: "Pr0gramm".into(),
        webpage_url: url.to_string(),
        uploader: user,
        uploader_id: item["userId"].as_u64().map(|n| n.to_string()),
        like_count: item["up"].as_u64(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: item["thumb"].as_str().map(|t| url_join("https://thumb.pr0gramm.com/", t)),
        age_limit: Some(if flags & 0b110 != 0 { 18 } else { 0 }),
        tags: tags.into_iter().map(|t| t.1).collect(),
        subtitles,
        formats: formats(&item),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(video_id("https://pr0gramm.com/new/video/5466437").as_deref(), Some("5466437"));
        assert_eq!(video_id("https://pr0gramm.com/new/3052805:comment28391322").as_deref(), Some("3052805"));
        assert_eq!(video_id("https://pr0gramm.com/new/Gianna%20Michaels/5848332").as_deref(), Some("5848332"));
        assert_eq!(video_id("https://pr0gramm.com/top/5895149").as_deref(), Some("5895149"));
        assert_eq!(video_id("https://pr0gramm.com/static/5466437").as_deref(), Some("5466437"));
        assert_eq!(video_id("https://pr0gramm.com/user/froschler/dafur-ist-man-hier/5091290").as_deref(), Some("5091290"));
        assert!(!matches("https://pr0gramm.com/5466437"));
        assert!(!matches("https://pr0gramm.com/new"));
    }

    #[test]
    fn flags_errors_formats() {
        assert_eq!(flags(None), 0b10001);
        assert_eq!(flags(Some("pp=x; other=1")), 0b11001);
        assert_eq!(flags(Some("pp=x; me=%7B%22verified%22%3Atrue%7D")), 0b11111);
        assert_eq!(api_error(&json!({"error":"forbidden","msg":"Nicht eingeloggt"}), false).unwrap().code, "LOGIN_REQUIRED");
        assert_eq!(api_error(&json!({"error":"nsfwRequired"}), true).unwrap().code, "LOGIN_REQUIRED");
        assert!(api_error(&json!({"items":[]}), false).is_none());
        let item = json!({"image": "2023/01/a.mp4", "variants": [{"name": "vp9s", "path": "/2023/01/a-vp9s.webm", "mimeType": "video/webm", "codec": "vp9", "width": 640, "height": 360}]});
        let f = formats(&item);
        assert_eq!(f[0].url, "https://img.pr0gramm.com/2023/01/a-vp9s.webm");
        assert_eq!((f[0].ext.as_str(), f[0].height), ("webm", Some(360)));
        let plain = formats(&json!({"image": "2019/03/b.mp4", "width": 1280, "height": 720}));
        assert_eq!(plain[0].url, "https://img.pr0gramm.com/2019/03/b.mp4");
    }
}
