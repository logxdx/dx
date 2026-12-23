//! GoPro shared videos (`gopro.com/v/<id>`), as yt-dlp's GoPro extractor. The share page now loads its data in the
//! browser, so dx asks the same api.gopro.com endpoints the page does: the collection (title, date, owner), its
//! media, and the media's download variations (source, 1080p proxy, 240p...).

use super::common::media;
use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

const API: &str = "https://api.gopro.com";
const ACCEPT_COLLECTIONS: &str = "application/vnd.gopro.jk.collections+json; version=2.0.0";
const ACCEPT_MEDIA: &str = "application/vnd.gopro.jk.media+json; version=2.0.0";

fn share_id(url: &str) -> Option<String> {
    if host(url) != "gopro.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [v, id, ..] if v == "v" && !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    share_id(url).is_some()
}

fn variations(d: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for v in d["_embedded"]["variations"].as_array().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = jstr(v, &["type"]).unwrap_or_else(|| "mp4".into());
        if !matches!(ext.as_str(), "mp4" | "mov" | "jpg" | "jpeg" | "webm") {
            continue;
        }
        let id = jstr(v, &["label"]).or_else(|| jstr(v, &["quality"])).unwrap_or_else(|| ext.clone());
        let mut f = Format::http(&id, &u, &ext);
        f.format_note = jstr(v, &["quality"]);
        f.width = ju64(v, &["width"]).map(|x| x as u32);
        f.height = ju64(v, &["height"]).map(|x| x as u32);
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = share_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let nf = |e: ExtractError| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("GoPro: share {id} was removed or does not exist")),
        "HTTP_FORBIDDEN" => ExtractError::login("GoPro: this share is private"),
        _ => e,
    };
    let col = http
        .get_json(&format!("{API}/collections/{id}?fields=title,gopro_user_id,media_count,created_at,livestream_collection"), &[("Accept", ACCEPT_COLLECTIONS)])
        .await
        .map_err(nf)?;
    let items = http.get_json(&format!("{API}/collections/{id}/media"), &[("Accept", ACCEPT_MEDIA)]).await.map_err(nf)?;
    let item = items["_embedded"]["media"].get(0).cloned().ok_or_else(|| ExtractError::unavailable("GoPro: this share has no media"))?;
    let mid = jstr(&item, &["id"]).ok_or_else(|| ExtractError::parse("GoPro: media without id"))?;
    let dl = http.get_json(&format!("{API}/media/{mid}/download"), &[("Accept", ACCEPT_MEDIA)]).await.map_err(nf)?;
    let formats = variations(&dl);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("GoPro: no downloadable rendition"));
    }
    let title = jstr(&col, &["title"]).map(|t| t.replace('\n', " ")).unwrap_or_else(|| id.clone());
    let mut m = media("GoPro", &id, &title, &format!("https://gopro.com/v/{id}"));
    m.formats = formats;
    m.timestamp = jstr(&col, &["created_at"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    // `source_duration` is in milliseconds (yt-dlp passes it through unscaled).
    m.duration = jnum(&item, &["source_duration"]).map(|ms| ms / 1000.0);
    if let Some(uid) = jstr(&col, &["gopro_user_id"]) {
        if let Ok(acc) = http.get_json(&format!("{API}/v1/accounts?gopro_user_id={uid}"), &[]).await {
            m.uploader_id = jstr(&acc, &["0", "nickname"]);
        }
        m.uploader_id = m.uploader_id.or(Some(uid));
    }
    m.uploader = m.uploader_id.clone();
    m.thumbnail = dl["_embedded"]["sprites"].get(0).and_then(|s| jstr(s, &["frames", "0", "url"]));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(share_id("https://gopro.com/v/ZNVvED8QDzR5V").as_deref(), Some("ZNVvED8QDzR5V"));
        assert_eq!(share_id("https://www.gopro.com/v/KRm6Vgp2peg4e?x=1").as_deref(), Some("KRm6Vgp2peg4e"));
        assert_eq!(share_id("https://gopro.com/en/us/shop"), None);
    }

    #[test]
    fn parse() {
        let d = serde_json::json!({"_embedded": {"variations": [
            {"quality": "1520p", "label": "source", "type": "mp4", "width": 2704, "height": 1520, "url": "https://m/1.mp4"},
            {"quality": "240p", "label": "mp4_low", "type": "mp4", "width": 426, "height": 240, "url": "https://m/2.mp4"},
            {"label": "sprite", "type": "sprite", "url": "https://m/s"}]}});
        let f = variations(&d);
        assert_eq!(f.len(), 2);
        assert_eq!((f[1].format_id.as_str(), f[1].height), ("mp4_low", Some(240)));
    }
}
