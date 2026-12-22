//! Nebula videos (`nebula.tv/videos/<slug>`, also on watchnebula.com and nebula.app): metadata from the public content
//! API, the HLS manifest with a playback token. Without a session the token is an anonymous one, which plays the
//! videos Nebula offers as free samples; everything else answers `LOGIN_REQUIRED`. A `--cookies` file from a signed-in
//! browser (its `nebula_auth.apiToken` cookie) plays what that account can watch.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

const CONTENT: &str = "https://content.api.nebula.app";

fn slug(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "nebula.tv" | "beta.nebula.tv" | "nebula.app" | "watchnebula.com") {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [v, s] if v == "videos" && !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => Some(s.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The `nebula_auth.apiToken` cookie of a signed-in browser session, if the cookies file has one.
fn api_token(http: &Http) -> Option<String> {
    let c = http.cookie_header("https://nebula.tv/")?;
    c.split("; ").find_map(|kv| kv.strip_prefix("nebula_auth.apiToken=")).map(|v| v.trim_matches('"').to_string()).filter(|v| !v.is_empty())
}

fn manifest_url(id: &str, token: &str) -> Option<String> {
    let kind = id.split(':').next().filter(|k| !k.is_empty())?;
    Some(format!("{CONTENT}/{kind}s/{id}/manifest.m3u8?token={}&app_version=23.10.0&platform=ios", crate::extract::util::enc(token)))
}

fn thumbnails(v: &Value) -> Vec<Thumbnail> {
    let mut out: Vec<Thumbnail> = v["images"]["thumbnail"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            Some(Thumbnail { url: jstr(s, &["src"])?, width: jnum(s, &["width"]).map(|x| x as u32), height: jnum(s, &["height"]).map(|x| x as u32) })
        })
        .collect();
    out.sort_by_key(|t| t.width.unwrap_or(0));
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let meta = match http.get_json(&format!("{CONTENT}/content/videos/{slug}"), &[]).await {
        Ok(m) => m,
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable(format!("Nebula: no video {slug}"))),
        Err(e) => return Err(e),
    };
    let id = jstr(&meta, &["id"]).ok_or_else(|| ExtractError::parse("Nebula: video without an id"))?;
    let signed_in = api_token(http);
    let auth_header = signed_in.as_ref().map(|t| format!("Token {t}"));
    let headers: Vec<(&str, &str)> = auth_header.as_deref().map(|h| vec![("Authorization", h)]).unwrap_or_default();
    let auth = http.post_empty("https://users.api.nebula.app/api/v1/authorization/", &headers).await?;
    let token = jstr(&auth, &["token"]).ok_or_else(|| ExtractError::parse("Nebula: no playback token"))?;
    let manifest = manifest_url(&id, &token).ok_or_else(|| ExtractError::parse("Nebula: bad video id"))?;
    // The manifest link redirects to the CDN copy; its segments are relative to that one.
    let playlist = match http.probe(&manifest, &[]).await {
        Ok((final_url, _, _)) => final_url,
        Err(e) if e.code == "HTTP_FORBIDDEN" => {
            return Err(ExtractError::login(if signed_in.is_some() {
                "Nebula: this account can't watch this video (is the subscription active?)"
            } else {
                "Nebula: this video is for subscribers; pass --cookies from a signed-in browser session"
            }))
        }
        Err(e) => return Err(e),
    };
    let ts = jstr(&meta, &["published_at"]).and_then(|t| unix_from_iso(&t));
    let thumbs = thumbnails(&meta);
    Ok(Extracted::Video(Media {
        id: id.split(':').nth(1).unwrap_or(&id).to_string(),
        title: jstr(&meta, &["title"]).unwrap_or_else(|| slug.clone()),
        extractor: "nebula:video".into(),
        webpage_url: format!("https://nebula.tv/videos/{slug}"),
        uploader: jstr(&meta, &["channel_title"]),
        uploader_id: jstr(&meta, &["channel_slug"]),
        channel: jstr(&meta, &["channel_title"]),
        channel_id: jstr(&meta, &["channel_id"]).map(|c| c.split(':').nth(1).unwrap_or(&c).to_string()),
        description: jstr(&meta, &["description"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&meta, &["duration"]),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats: vec![Format::hls("hls", &playlist)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("https://nebula.tv/videos/that-time-disney-remade-beauty-and-the-beast").as_deref(), Some("that-time-disney-remade-beauty-and-the-beast"));
        assert_eq!(slug("https://watchnebula.com/videos/abc-def").as_deref(), Some("abc-def"));
        assert_eq!(slug("https://nebula.tv/lindsayellis"), None);
        assert_eq!(slug("https://nebula.tv/videos"), None);
    }

    #[test]
    fn manifest() {
        assert_eq!(
            manifest_url("video_episode:84ed544d", "a.b+c").as_deref(),
            Some("https://content.api.nebula.app/video_episodes/video_episode:84ed544d/manifest.m3u8?token=a.b%2Bc&app_version=23.10.0&platform=ios")
        );
    }
}
