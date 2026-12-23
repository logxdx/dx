//! Screencastify (`watch.screencastify.com/v/<id>`, `app.screencastify.com/v2|v3/watch/<id>`): a recording through
//! the watch API, as DASH and HLS manifests signed by a query that every manifest and segment link must carry.
//! Recordings shared only inside an organisation answer LOGIN_REQUIRED.

use super::common::re;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:watch\.screencastify\.com/v|app\.screencastify\.com/v[23]/watch)/([^/?#]+)")
        .captures(url)
        .map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn with_query(u: &str, q: &str) -> String {
    if q.is_empty() {
        u.to_string()
    } else {
        format!("{u}{}{q}", if u.contains('?') { '&' } else { '?' })
    }
}

fn media(info: &serde_json::Value, id: &str, url: &str) -> Result<Media> {
    let q = jstr(info, &["manifest", "auth", "query"]).unwrap_or_default();
    let mut formats = Vec::new();
    for (key, dash) in [("url", true), ("hlsUrl", false)] {
        let Some(u) = jstr(info, &["manifest", key]) else { continue };
        let mut f = if dash { Format::dash("dash", &with_query(&u, &q)) } else { Format::hls("hls", &with_query(&u, &q)) };
        if !q.is_empty() {
            f.segment_query = Some(q.clone());
        }
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Screencastify: this recording has no stream (still processing?)"));
    }
    Ok(Media {
        id: id.to_string(),
        title: jstr(info, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Screencastify".into(),
        webpage_url: url.to_string(),
        description: jstr(info, &["description"]),
        uploader: jstr(info, &["userName"]),
        uploader_id: jstr(info, &["userId"]),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://umbrella.svc.screencastify.com/api/umbrellaService/watch/{id}");
    let (status, info) = http.get_json_status(&api, &[]).await?;
    if status >= 400 {
        let err = jstr(&info, &["error"]).unwrap_or_default();
        return Err(match status {
            401 | 403 => ExtractError::login(format!(
                "Screencastify: this recording is restricted ({err}); its owner shares it only with signed-in viewers, try --cookies"
            )),
            404 => ExtractError::unavailable("Screencastify: no such recording"),
            _ => ExtractError::new("HTTP_STATUS", format!("Screencastify answered {status} {err}")),
        });
    }
    Ok(Extracted::Video(media(&info, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://watch.screencastify.com/v/sYVkZip3quLKhHw4Ybk8").as_deref(), Some("sYVkZip3quLKhHw4Ybk8"));
        assert_eq!(video_id("https://app.screencastify.com/v3/watch/J5N7H11wofDN1jZUCr3t").as_deref(), Some("J5N7H11wofDN1jZUCr3t"));
        assert_eq!(video_id("https://app.screencastify.com/v2/watch/BQ26VbUdfbQLhKzkktOk").as_deref(), Some("BQ26VbUdfbQLhKzkktOk"));
        assert!(video_id("https://app.screencastify.com/v1/watch/x").is_none());
    }

    #[test]
    fn api() {
        let v = serde_json::json!({"title": "Lesson", "description": "", "userName": "Scott",
            "manifest": {"url": "https://d/a/dash.mpd", "hlsUrl": "https://d/a/main.m3u8", "auth": {"query": "Expires=1&Signature=x"}}});
        let m = media(&v, "J5", "https://u").unwrap();
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[0].url, "https://d/a/dash.mpd?Expires=1&Signature=x");
        assert_eq!(m.formats[1].segment_query.as_deref(), Some("Expires=1&Signature=x"));
        assert_eq!(m.uploader.as_deref(), Some("Scott"));
        assert_eq!(m.description, None);
    }
}
