//! Yandex Disk public links (`yadi.sk/i/<id>`, `yadi.sk/d/<id>`, `disk.yandex.<tld>/...`, `disk.360.yandex.ru/...`,
//! `.../public?hash=`): the file through Yandex's public Disk API (`cloud-api.yandex.net/v1/disk/public/resources`,
//! its `/download` link), and, when the page itself opens, the web player's HLS renditions (`store-prefetch` data and
//! `/public/api/get-video-streams`). A shared folder is a playlist of its media files (`<link>#dx-item=<path>`). The
//! web page often answers with Yandex's captcha, which dx doesn't solve; the API needs no page.

use crate::extract::util::{enc, html_unescape, jnum, jstr, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

const API: &str = "https://cloud-api.yandex.net/v1/disk/public/resources";
const ITEM: &str = "#dx-item=";

fn parse(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^https?://(yadi\.sk|disk\.(?:360\.)?yandex\.(?:az|by|co(?:m(?:\.(?:am|ge|tr))?|\.il)|ee|fr|k[gz]|l[tv]|md|t[jm]|u[az]|ru))/(?:[di]/|public.*?\bhash=)([^/?#&]+)").unwrap()
    });
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn api_error(v: &Value) -> ExtractError {
    match jstr(v, &["error"]).as_deref() {
        Some("DiskNotFoundError") => ExtractError::unavailable("Yandex Disk: this file does not exist or is no longer shared"),
        Some("DiskResourceDownloadLimitExceededError") => ExtractError::unavailable("Yandex Disk: the file's download limit is reached for today"),
        Some(e) => ExtractError::unavailable(format!("Yandex Disk: {e}: {}", jstr(v, &["description"]).unwrap_or_default())),
        None => ExtractError::unavailable("Yandex Disk: the API gave no answer"),
    }
}

/// `public_key=<link>[&path=<path>]`.
fn key_query(link: &str, path: Option<&str>) -> String {
    let mut q = format!("public_key={}", enc(link));
    if let Some(p) = path {
        q.push_str(&format!("&path={}", enc(p)));
    }
    q
}

/// The web player's HLS renditions (`videos` of `get-video-streams`), with the duration in seconds.
fn stream_formats(streams: &Value) -> (Vec<Format>, Option<f64>) {
    let mut out = Vec::new();
    for v in streams["videos"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]) else { continue };
        if jstr(v, &["dimension"]).as_deref() == Some("adaptive") {
            out.push(Format::hls("hls", &u));
        } else {
            let h = jnum(v, &["size", "height"]).map(|h| h as u32);
            let mut f = Format::hls(&h.map(|h| format!("hls-{h}p")).unwrap_or_else(|| "hls-single".into()), &u);
            f.height = h;
            f.width = jnum(v, &["size", "width"]).map(|w| w as u32);
            out.push(f);
        }
    }
    (out, jnum(streams, &["duration"]).map(|d| d / 1000.0))
}

/// The page's `store-prefetch` JSON, if the page opened (not a captcha).
async fn page_store(http: &Http, link: &str) -> Option<Value> {
    let (final_url, html) = http.get_text(link, &[]).await.ok()?;
    if final_url.contains("showcaptcha") {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"(?s)<script[^>]+id="store-prefetch"[^>]*>\s*(\{.+?\})\s*</script>"#).unwrap());
    serde_json::from_str(&html_unescape(&re.captures(&html)?[1])).ok()
}

async fn web_streams(http: &Http, link: &str, domain: &str) -> (Vec<Format>, Option<f64>, Option<String>) {
    let Some(store) = page_store(http, link).await else { return (vec![], None, None) };
    let root = jstr(&store, &["rootResourceId"]).unwrap_or_default();
    let res = &store["resources"][&root];
    let uploader = jstr(res, &["uid"]).and_then(|uid| jstr(&store, &["users", &uid, "displayName"]));
    let (mut f, mut d) = stream_formats(&res["videoStreams"]);
    if f.is_empty() {
        if let Some(sk) = jstr(&store, &["environment", "sk"]) {
            let hash = jstr(res, &["hash"]).unwrap_or_else(|| link.to_string());
            let body = json!({"hash": hash, "sk": sk}).to_string();
            if let Ok(v) = http.post_raw(&format!("https://{domain}/public/api/get-video-streams"), body, &[("Content-Type", "text/plain")]).await {
                (f, d) = stream_formats(&v["data"]);
            }
        }
    }
    (f, d, uploader)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (link, path) = match url.split_once(ITEM) {
        Some((l, p)) => (l.to_string(), Some(crate::extract::util::query_param(&format!("https://x/?p={p}"), "p").unwrap_or_else(|| p.to_string()))),
        None => (url.to_string(), None),
    };
    let (domain, id) = parse(&link).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, res) = http.get_json_status(&format!("{API}?{}&limit=1000", key_query(&link, path.as_deref())), &[]).await?;
    if status >= 400 {
        return Err(api_error(&res));
    }
    if jstr(&res, &["type"]).as_deref() == Some("dir") {
        let entries: Vec<Entry> = res["_embedded"]["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| jstr(i, &["type"]).as_deref() == Some("file"))
            .filter(|i| matches!(jstr(i, &["media_type"]).as_deref(), Some("video" | "audio")))
            .filter_map(|i| {
                let p = jstr(i, &["path"])?;
                Some(Entry { url: format!("{link}{ITEM}{}", enc(&p)), id: Some(p), title: jstr(i, &["name"]), ..Default::default() })
            })
            .collect();
        if entries.is_empty() {
            return Err(ExtractError::unavailable("Yandex Disk: this folder has no video or audio files"));
        }
        return Ok(Extracted::Playlist(Playlist {
            id,
            title: jstr(&res, &["name"]).unwrap_or_default(),
            extractor: "YandexDisk".into(),
            webpage_url: link,
            uploader: None,
            entries,
        }));
    }
    let name = jstr(&res, &["name"]).unwrap_or_else(|| id.clone());
    let (dstatus, dl) = http.get_json_status(&format!("{API}/download?{}", key_query(&link, path.as_deref())), &[]).await?;
    let mut formats = Vec::new();
    let source = if dstatus < 400 { jstr(&dl, &["href"]) } else { None }.or_else(|| jstr(&res, &["file"]));
    if let Some(href) = source {
        let ext = url_ext(&format!("https://x/{name}"))
            .or_else(|| jstr(&res, &["mime_type"]).and_then(|m| crate::extract::util::mime_ext(&m).map(str::to_string)))
            .unwrap_or_else(|| "mp4".into());
        let mut f = Format::http("source", &href, &ext);
        f.filesize = jnum(&res, &["size"]).map(|s| s as u64);
        f.preference = Some(1);
        if jstr(&res, &["media_type"]).as_deref() == Some("audio") {
            f = f.audio_only(&ext);
        }
        formats.push(f);
    }
    let mut duration = None;
    let mut uploader = None;
    if path.is_none() && jstr(&res, &["media_type"]).as_deref() == Some("video") {
        let (f, d, u) = web_streams(http, &link, &domain).await;
        formats.extend(f);
        duration = d;
        uploader = u;
    }
    if formats.is_empty() {
        return Err(if dstatus >= 400 { api_error(&dl) } else { ExtractError::unavailable("Yandex Disk: no download link for this file") });
    }
    let short_id = jstr(&res, &["public_url"]).and_then(|u| parse(&u)).map(|(_, i)| i).unwrap_or(id);
    Ok(Extracted::Video(Media {
        id: short_id,
        title: name.clone(),
        extractor: "YandexDisk".into(),
        webpage_url: url.to_string(),
        uploader,
        duration,
        view_count: jnum(&res, &["views_count"]).map(|v| v as u64),
        thumbnail: jstr(&res, &["preview"]),
        filename: Some(name),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("https://yadi.sk/i/VdOeDou8eZs6Y"), Some(("yadi.sk".into(), "VdOeDou8eZs6Y".into())));
        assert_eq!(parse("https://yadi.sk/d/h3WAXvDS3Li3Ce").map(|x| x.1), Some("h3WAXvDS3Li3Ce".into()));
        assert_eq!(
            parse("https://yadi.sk/public?hash=5DZ296JK9GWCLp02f6jrObjnctjRxMs8L6%2B%2FuhNqk38%3D").map(|x| x.1),
            Some("5DZ296JK9GWCLp02f6jrObjnctjRxMs8L6%2B%2FuhNqk38%3D".into())
        );
        assert_eq!(parse("https://disk.360.yandex.ru/i/TM2xsIVsgjY4uw"), Some(("disk.360.yandex.ru".into(), "TM2xsIVsgjY4uw".into())));
        assert!(matches("https://disk.yandex.com.tr/d/abc"));
        assert!(!matches("https://disk.yandex.ru/client/disk"));
        assert!(!matches("https://yandex.ru/video/preview/123"));
    }

    #[test]
    fn streams() {
        let v: Value = serde_json::from_str(r#"{"duration":95000,"videos":[{"dimension":"adaptive","url":"https://s/master.m3u8"},
            {"dimension":"720p","url":"https://s/720.m3u8","size":{"width":1280,"height":720}}]}"#).unwrap();
        let (f, d) = stream_formats(&v);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "hls-720p");
        assert_eq!(d, Some(95.0));
        assert_eq!(api_error(&serde_json::from_str(r#"{"error":"DiskNotFoundError"}"#).unwrap()).code, "VIDEO_UNAVAILABLE");
        assert!(key_query("https://yadi.sk/d/x", Some("/a b.mp4")).ends_with("&path=%2Fa+b.mp4"));
    }
}
