//! Spotlightr (`<account>.cdn.spotlightr.com/watch/<base64 id>`, `videos.cdn.spotlightr.com/watch/<id>`, also the
//! `/publish/` player link): the player's `playerSettings` call. A video whose source is on YouTube or Vimeo is handed
//! to that extractor; an offered download is used as is; an unencrypted HLS stream is downloaded. Spotlightr's own
//! encrypted streams hide their AES key behind an obfuscation in the player (or use Widevine/FairPlay), so they
//! answer DRM_PROTECTED.

use crate::extract::util::{base64_decode, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The numeric video id (links carry it base64-encoded).
fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    if !(h.ends_with(".spotlightr.com") || h == "spotlightr.com") {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "watch" || s == "publish")?;
    let raw = p.get(i + 1)?;
    let raw = url::form_urlencoded::parse(format!("x={raw}").as_bytes()).next().map(|(_, v)| v.into_owned())?;
    if raw.chars().all(|c| c.is_ascii_digit()) {
        return Some(raw);
    }
    let decoded = String::from_utf8(base64_decode(&raw)?).ok()?;
    decoded.chars().all(|c| c.is_ascii_digit()).then_some(decoded).filter(|d| !d.is_empty())
}

/// What the player would play: a link for another extractor, or the stream/file of Spotlightr's own.
enum Source {
    Elsewhere(String),
    Encrypted,
    Own(Vec<Format>),
}

fn source(v: &Value) -> Source {
    let main = jstr(v, &["URL"]).unwrap_or_default();
    if super::youtube::matches(&main) || super::vimeo::matches(&main) {
        return Source::Elsewhere(main);
    }
    if jnum(v, &["drm"]).is_some_and(|d| d > 0.0) {
        return Source::Encrypted;
    }
    let mut formats = Vec::new();
    if let Some(d) = jstr(v, &["downloadURL"]).filter(|u| u.starts_with("http")) {
        let mut f = Format::http("download", &d, crate::extract::util::url_ext(&d).as_deref().unwrap_or("mp4"));
        f.preference = Some(1);
        formats.push(f);
    }
    if main.contains(".m3u8") {
        if main.contains("-e.m3u8") {
            if formats.is_empty() {
                return Source::Encrypted;
            }
        } else {
            formats.push(Format::hls("hls", &main));
        }
    } else if main.starts_with("http") && crate::extract::util::url_ext(&main).is_some_and(|e| e == "mp4" || e == "webm" || e == "mov") {
        formats.push(Format::http("http", &main, "mp4"));
    }
    Source::Own(formats)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = crate::extract::util::unsmuggle_referer(url);
    let id = video_id(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let api = format!(
        "https://api.spotlightr.com/video/playerSettings?videoID={id}&browser=Chrome&device=Desktop&cookie=&domain={}&omitViewGenerate=true",
        crate::extract::util::enc(&host(&url))
    );
    let d = match http.get_json(&api, &[]).await {
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable("Spotlightr: no such video")),
        other => other?,
    };
    let v = &d["insertView"]["video"];
    if v.is_null() {
        return Err(ExtractError::unavailable("Spotlightr: no such video (or limited to the site that embeds it)"));
    }
    let formats = match source(v) {
        Source::Elsewhere(u) => return Ok(Extracted::Url { url: u }),
        Source::Encrypted => return Err(ExtractError::drm("Spotlightr")),
        Source::Own(f) if f.is_empty() => return Err(ExtractError::unavailable("Spotlightr: the player has no playable source")),
        Source::Own(f) => f,
    };
    let thumb = jstr(v, &["thumbnail"]).filter(|t| t.starts_with("http"));
    let ts = jstr(v, &["created"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(v, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "spotlightr".into(),
        webpage_url: url.clone(),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_sources() {
        assert_eq!(video_id("https://videos.cdn.spotlightr.com/watch/MTU4OTIyMw==").as_deref(), Some("1589223"));
        assert_eq!(video_id("https://ghvideo.cdn.spotlightr.com/watch/MTI0NzgyNA%3D%3D?fallback=true").as_deref(), Some("1247824"));
        assert_eq!(video_id("https://spotlightr.com/pricing"), None);
        assert!(matches!(source(&json!({"URL":"https://youtu.be/c3kGkZSLyc0"})), Source::Elsewhere(u) if u == "https://youtu.be/c3kGkZSLyc0"));
        assert!(matches!(source(&json!({"URL":"https://s3-spotlightr-output.b-cdn.net/9/abcplaylist-1080-e.m3u8","downloadURL":""})), Source::Encrypted));
        assert!(matches!(source(&json!({"URL":"https://s3/x/playlist.m3u8","drm":0})), Source::Own(f) if f.len() == 1));
        assert!(matches!(source(&json!({"URL":"https://s3/x/playlist.m3u8","drm":1})), Source::Encrypted));
    }
}
