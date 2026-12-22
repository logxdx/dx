//! Flickr videos (`flickr.com/photos/<user>/<id>`, `flic.kr/p/<base58>`) through the REST API with the site's own
//! public key (from `hermes_error_beacon.gne`, as yt-dlp does): `photos.getInfo`, then `video.getStreamInfo` for the
//! renditions.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://api.flickr.com/services/rest";
/// Renditions, worst to best (yt-dlp's order).
const QUALITY: &[&str] = &["288p", "iphone_wifi", "100", "300", "700", "360p", "appletv", "720p", "1080p", "orig"];

pub fn matches(url: &str) -> bool {
    photo_id(url).is_some()
}

fn photo_id(url: &str) -> Option<String> {
    let h = host(url);
    let p = path_parts(url);
    if h == "flic.kr" {
        return match p.as_slice() {
            [k, code] if k == "p" => base58(code).map(|n| n.to_string()),
            _ => None,
        };
    }
    if h != "flickr.com" && h != "secure.flickr.com" {
        return None;
    }
    match p.as_slice() {
        [k, _, id, ..] if k == "photos" && id.len() >= 6 && id.bytes().all(|b| b.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

/// Flickr's short links are the photo id in base 58.
fn base58(s: &str) -> Option<u64> {
    const A: &[u8] = b"123456789abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ";
    s.bytes().try_fold(0u64, |acc, c| acc.checked_mul(58)?.checked_add(A.iter().position(|a| *a == c)? as u64))
}

async fn call(http: &Http, method: &str, key: &str, id: &str, secret: Option<&str>) -> Result<Value> {
    let mut u = format!("{API}?method=flickr.{method}&photo_id={id}&api_key={}&format=json&nojsoncallback=1", enc(key));
    if let Some(s) = secret {
        u.push_str(&format!("&secret={}", enc(s)));
    }
    let d = http.get_json(&u, &[("Referer", "https://www.flickr.com/")]).await?;
    if d["stat"] != "ok" {
        let msg = jstr(&d, &["message"]).unwrap_or_else(|| "API error".into());
        return Err(match d["code"].as_i64() {
            Some(1) => ExtractError::new("NOT_FOUND", format!("Flickr: {msg}")),
            Some(2) => ExtractError::login(format!("Flickr: {msg}")),
            _ => ExtractError::parse(format!("Flickr: {msg}")),
        });
    }
    Ok(d)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = photo_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let key = http
        .get_json("https://www.flickr.com/hermes_error_beacon.gne", &[])
        .await
        .ok()
        .and_then(|d| jstr(&d, &["site_key"]))
        .ok_or_else(|| ExtractError::parse("Flickr: no site key"))?;
    let info = call(http, "photos.getInfo", &key, &id, None).await?;
    let photo = &info["photo"];
    if photo["media"] != "video" {
        return Err(ExtractError::unavailable("this Flickr item is a photo, not a video"));
    }
    let secret = jstr(photo, &["secret"]);
    let streams = call(http, "video.getStreamInfo", &key, &id, secret.as_deref()).await?;
    let formats: Vec<Format> = streams["streams"]["stream"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let kind = match &s["type"] {
                Value::String(t) => t.clone(),
                v => v.to_string(),
            };
            let u = jstr(s, &["_content"])?;
            let mut f = if u.contains(".m3u8") { Format::hls(&kind, &u) } else { Format::http(&kind, &u, "mp4") };
            f.preference = QUALITY.iter().position(|q| *q == kind).map(|p| p as i32);
            Some(f)
        })
        .collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Flickr gave no streams for this video"));
    }
    let ts = jnum(photo, &["dates", "posted"]).map(|t| t as i64);
    let owner = &photo["owner"];
    let path = jstr(owner, &["path_alias"]).or_else(|| jstr(owner, &["nsid"]));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(photo, &["title", "_content"]).unwrap_or_else(|| id.clone()),
        extractor: "flickr".into(),
        webpage_url: path.as_ref().map(|p| format!("https://www.flickr.com/photos/{p}/{id}/")).unwrap_or_else(|| url.to_string()),
        description: jstr(photo, &["description", "_content"]),
        uploader: jstr(owner, &["realname"]).or_else(|| jstr(owner, &["username"])),
        uploader_id: jstr(owner, &["nsid"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(photo, &["video", "duration"]),
        view_count: jnum(photo, &["views"]).map(|v| v as u64),
        tags: photo["tags"]["tag"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["_content"])).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::photo_id("http://www.flickr.com/photos/forestwander-nature-pictures/5645318632/in/photostream/").as_deref(), Some("5645318632"));
        assert_eq!(super::photo_id("https://www.flickr.com/photos/forestwander-nature-pictures/"), None);
        // flic.kr/p/9ARJxS is photo 5645318632 (base 58).
        assert_eq!(super::base58("9ARJxS"), Some(5645318632));
    }
}
