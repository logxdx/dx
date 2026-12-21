//! Loom (`loom.com/share/<id>`, `loom.com/embed/<id>`) through the web app's GraphQL API: the recording's signed
//! HLS, DASH or MP4 link and its CloudFront cookies. Password-protected recordings answer LOGIN_REQUIRED.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Protocol, Result};
use serde_json::{json, Value};

const QUERY: &str = "query GetVideoSource($videoId: ID!, $password: String, $acceptableMimes: [CloudfrontVideoAcceptableMime]) { getVideo(id: $videoId, password: $password) { __typename ... on RegularUserVideo { id name description createdAt owner { display_name } video_properties { duration width height } nullableRawCdnUrl(acceptableMimes: $acceptableMimes, password: $password) { url credentials { Policy Signature KeyPairId } } } } }";

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "loom.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [kind, id, ..] if (kind == "share" || kind == "embed") && id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()) => Some(id.clone()),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = json!({
        "operationName": "GetVideoSource",
        "variables": {"videoId": id, "password": null, "acceptableMimes": ["DASH", "M3U8", "MP4", "WEBM"]},
        "query": QUERY,
    });
    let headers = [
        ("Accept", "application/json"),
        ("apollographql-client-name", "web"),
        ("apollographql-client-version", "45a5bd4"),
        ("x-loom-request-source", "loom_web_45a5bd4"),
        ("Origin", "https://www.loom.com"),
    ];
    let d = http.post_json("https://www.loom.com/graphql", &body, &headers).await?;
    let v = d.pointer("/data/getVideo").cloned().unwrap_or(Value::Null);
    match jstr(&v, &["__typename"]).as_deref() {
        Some("VideoPasswordMissingOrIncorrect") => return Err(ExtractError::login("Loom: this recording is password-protected")),
        Some("PrivateVideo") => return Err(ExtractError::login("Loom: this recording is private")),
        None => return Err(ExtractError::unavailable("Loom: recording not found")),
        _ => {}
    }
    let src = jstr(&v, &["nullableRawCdnUrl", "url"]).ok_or_else(|| ExtractError::unavailable("Loom gave no link for this recording"))?;
    // The manifest's own segments are signed with CloudFront cookies, not the query string.
    let creds = &v["nullableRawCdnUrl"]["credentials"];
    let cookie = match (jstr(creds, &["Policy"]), jstr(creds, &["Signature"]), jstr(creds, &["KeyPairId"])) {
        (Some(p), Some(s), Some(k)) => Some(format!("CloudFront-Policy={p}; CloudFront-Signature={s}; CloudFront-Key-Pair-Id={k}")),
        _ => None,
    };
    let path = src.split('?').next().unwrap_or(&src).to_ascii_lowercase();
    let mut f = if path.ends_with(".m3u8") {
        Format::hls("hls-raw", &src)
    } else if path.ends_with(".mpd") {
        Format::dash("dash-raw", &src)
    } else {
        let ext = if path.ends_with(".webm") { "webm" } else { "mp4" };
        Format::http("http-raw", &src, ext)
    };
    if f.protocol == Protocol::Https {
        f.width = jnum(&v, &["video_properties", "width"]).map(|x| x as u32);
        f.height = jnum(&v, &["video_properties", "height"]).map(|x| x as u32);
    }
    if let Some(c) = &cookie {
        f = f.header("Cookie", c);
    }
    let ts = jstr(&v, &["createdAt"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&v, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "loom".into(),
        webpage_url: format!("https://www.loom.com/share/{id}"),
        description: jstr(&v, &["description"]),
        uploader: jstr(&v, &["owner", "display_name"]),
        duration: jnum(&v, &["video_properties", "duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![f],
        http_headers: [("Referer".to_string(), "https://www.loom.com/".to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("https://www.loom.com/share/43d05f362f734614a2e81b4694a3a523").as_deref(), Some("43d05f362f734614a2e81b4694a3a523"));
        assert_eq!(super::video_id("https://www.loom.com/embed/ddcf1c1ad21f451ea7468b1e33917e4e?t=1").as_deref(), Some("ddcf1c1ad21f451ea7468b1e33917e4e"));
        assert_eq!(super::video_id("https://www.loom.com/share/folder/997db4db046f43e5912f10dc5f817b5c"), None);
    }
}
