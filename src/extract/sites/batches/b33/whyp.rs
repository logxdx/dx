//! Whyp (`whyp.it/tracks/[<id>/]<slug>`): a track's audio files (lossy MP3, lossless FLAC, the original upload) from
//! the page's Nuxt payload (its Pinia store), as yt-dlp reads it.

use super::common::nuxt_data;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

/// (numeric id if the link has one, slug).
fn parts(url: &str) -> Option<(Option<String>, String)> {
    let c = crate::extract::util::regex_cached(r"^https?://(?:www\.)?whyp\.it/tracks/(?:(\d{5,})/)?([^/?#]+)").ok()?.captures(url)?;
    Some((c.get(1).map(|m| m.as_str().to_string()), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// The first object of a Pinia store's `data` map (keyed by id).
fn first_data(store: &Value) -> Option<&Value> {
    match &store["data"] {
        Value::Object(m) => m.values().find(|v| v.is_object()),
        Value::Array(a) => a.iter().find(|v| v.is_object()),
        _ => None,
    }
}

fn media_from(pinia: &Value, url: &str) -> Option<Media> {
    let t = first_data(&pinia["track"])?;
    let mut formats = Vec::new();
    for prefix in ["audio", "lossy", "lossless"] {
        let (url_key, size_key) = (format!("{prefix}_url"), format!("{prefix}_size"));
        let Some(u) = jstr(t, &[url_key.as_str()]).filter(|u| u.starts_with("http")) else { continue };
        let ext = url_ext(&u).unwrap_or_else(|| "mp3".into());
        let mut f = Format::http(prefix, &u, &ext).audio_only(&ext).header("Referer", "https://whyp.it/");
        f.filesize = jnum(t, &[size_key.as_str()]).map(|s| s as u64);
        f.preference = Some(if prefix == "lossless" { 10 } else { -1 });
        formats.push(f);
    }
    let user = first_data(&pinia["user"]);
    let ts = jstr(t, &["created_at"]).and_then(|d| unix_from_iso(&d));
    let id = jstr(t, &["id"])?;
    Some(Media {
        id: id.clone(),
        title: jstr(t, &["title"]).unwrap_or(id),
        extractor: "Whyp".into(),
        webpage_url: url.to_string(),
        description: jstr(t, &["description"]),
        duration: jnum(t, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(t, &["artwork_url"]).filter(|u| u.starts_with("http")),
        uploader: user.and_then(|u| jstr(u, &["username"])),
        uploader_id: user.and_then(|u| jstr(u, &["id"])),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| if e.code == "NOT_FOUND" { ExtractError::unavailable("Whyp: no such track") } else { e })?;
    let data = nuxt_data(&html).ok_or_else(|| ExtractError::parse("Whyp: no Nuxt data on the page"))?;
    let pinia = data.get("pinia").ok_or_else(|| ExtractError::parse("Whyp: no Pinia data"))?;
    let m = media_from(pinia, url).ok_or_else(|| ExtractError::parse("Whyp: no track data"))?;
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("Whyp: no audio for this track"));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(parts("https://whyp.it/tracks/18337/home-page-example-track-b4kq7"), Some((Some("18337".into()), "home-page-example-track-b4kq7".into())));
        assert_eq!(parts("https://www.whyp.it/tracks/example-track-HPuZgly3yViP"), Some((None, "example-track-HPuZgly3yViP".into())));
        assert!(!matches("https://whyp.it/users/brad"));
    }

    #[test]
    fn pinia() {
        let p = json!({"track": {"data": {"18337": {"id": 18337, "title": "Example Track", "lossy_url": "https://cdn.whyp.it/a.mp3?token=x", "lossless_url": "https://cdn.whyp.it/a.flac?token=y",
            "audio_url": null, "duration": 135.629, "created_at": "2022-01-26T17:03:03+00:00"}}},
            "user": {"data": {"1": {"id": 1, "username": "Brad"}}}});
        let m = media_from(&p, "https://whyp.it/tracks/x").unwrap();
        assert_eq!(m.id, "18337");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].ext, "flac");
        assert_eq!(m.formats[1].preference, Some(10));
        assert_eq!(m.uploader.as_deref(), Some("Brad"));
        assert_eq!(m.upload_date.as_deref(), Some("20220126"));
    }
}
