//! Gaia videos (`gaia.com/video/<slug>?fullplayer=feature|preview`; without `fullplayer` the feature is taken):
//! the node API names the feature and its preview, and the media API their HLS and DASH manifests. Members-only
//! features want a signed-in session: `--cookies` with Gaia's `auth` cookie.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;

/// (slug, "feature" | "preview")
fn parts(url: &str) -> Option<(String, String)> {
    if host(url) != "gaia.com" {
        return None;
    }
    let p = path_parts(url);
    let slug = match p.as_slice() {
        [v, slug] if v == "video" && !slug.is_empty() => slug.clone(),
        _ => return None,
    };
    let kind = match query_param(url, "fullplayer").as_deref() {
        Some("preview") => "preview",
        _ => "feature",
    };
    Some((slug, kind.to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// The JWT of a signed-in session, from the `auth` cookie (URL-encoded JSON) that `--cookies` carry.
fn jwt(http: &Http) -> Option<String> {
    let c = http.cookie_header("https://www.gaia.com/")?;
    let raw = c.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("auth="))?;
    let decoded: String = url::form_urlencoded::parse(format!("a={raw}").as_bytes()).next()?.1.into_owned();
    jstr(&serde_json::from_str::<Value>(&decoded).ok()?, &["jwt"])
}

fn field(node: &Value, key: &str, value_key: &str) -> Option<String> {
    jstr(node, &["fields", key, "0", value_key])
}

fn media(node: &Value, vdata: &Value, m: &Value, slug: &str) -> Result<Media> {
    let media_id = jstr(vdata, &["nid"]).unwrap_or_else(|| slug.to_string());
    let mut formats = Vec::new();
    if let Some(h) = jstr(m, &["mediaUrls", "bcHLS"]) {
        formats.push(Format::hls("hls", &h));
    }
    if let Some(d) = jstr(m, &["mediaUrls", "dash"]).filter(|d| d.contains("/clear/")) {
        formats.push(Format::dash("dash", &d));
    }
    if formats.is_empty() {
        return Err(ExtractError::login("Gaia: this video is for members; sign in and pass --cookies"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    for key in ["captions", "subtitles"] {
        for (lang, u) in m["textTracks"][key].as_object().into_iter().flatten() {
            if let Some(u) = u.as_str() {
                subtitles.entry(lang.clone()).or_insert_with(Vec::new).push(Subtitle {
                    url: u.to_string(),
                    ext: crate::extract::util::url_ext(u).unwrap_or_else(|| "vtt".into()),
                    name: None,
                });
            }
        }
    }
    let ts = jnum(node, &["created"]).map(|t| t as i64);
    Ok(Media {
        id: media_id,
        title: jstr(node, &["title"]).unwrap_or_else(|| slug.to_string()),
        extractor: "Gaia".into(),
        webpage_url: format!("https://www.gaia.com/video/{slug}"),
        description: field(node, "body", "value").or_else(|| field(node, "teaser", "value")).map(|d| d.trim().to_string()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(vdata, &["duration"]),
        like_count: ju64(node, &["fivestar", "up_count", "value"]),
        playlist: jstr(node, &["series", "title"]),
        formats,
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (slug, kind) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let path = http.get_json(&format!("https://brooklyn.gaia.com/pathinfo?path={}", enc(&format!("video/{slug}"))), &[]).await?;
    let nid = ju64(&path, &["id"]).ok_or_else(|| ExtractError::unavailable("Gaia: no such video"))?;
    let node = http.get_json(&format!("https://brooklyn.gaia.com/node/{nid}"), &[]).await?;
    let vdata = &node[kind.as_str()];
    let media_id = jstr(vdata, &["nid"]).ok_or_else(|| ExtractError::unavailable(format!("Gaia: this title has no {kind}")))?;
    let auth = jwt(http).map(|t| format!("Bearer {t}"));
    let headers: Vec<(&str, &str)> = auth.as_deref().map(|a| vec![("Authorization", a)]).unwrap_or_default();
    let (status, m) = http.get_json_status(&format!("https://brooklyn.gaia.com/media/{media_id}"), &headers).await?;
    if matches!(status, 401 | 403) {
        return Err(ExtractError::login("Gaia: this video is for members; sign in and pass --cookies"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Gaia media API answered {status}")));
    }
    Ok(Extracted::Video(media(&node, vdata, &m, &slug)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            parts("https://www.gaia.com/video/connecting-universal-consciousness?fullplayer=feature"),
            Some(("connecting-universal-consciousness".into(), "feature".into()))
        );
        assert_eq!(
            parts("https://www.gaia.com/video/connecting-universal-consciousness?fullplayer=preview"),
            Some(("connecting-universal-consciousness".into(), "preview".into()))
        );
        assert_eq!(parts("https://www.gaia.com/video/x").map(|p| p.1), Some("feature".into()));
        assert_eq!(parts("https://www.gaia.com/series/x"), None);
    }

    #[test]
    fn parse() {
        let node = serde_json::json!({"title": "Connecting", "created": 1447707266, "fields": {"body": [{"value": " About "}]}});
        let vdata = serde_json::json!({"nid": 89356, "duration": 936});
        let m = serde_json::json!({"mediaUrls": {"bcHLS": "https://m/hls/master.m3u8", "dash": "https://m/dash/live-baseurl/clear/x.mpd"},
            "textTracks": {"captions": {"en": "https://t/en.vtt"}}});
        let r = media(&node, &vdata, &m, "s").unwrap();
        assert_eq!((r.id.as_str(), r.formats.len()), ("89356", 2));
        assert_eq!(r.upload_date.as_deref(), Some("20151116"));
        assert_eq!(r.description.as_deref(), Some("About"));
        assert_eq!(r.subtitles["en"][0].url, "https://t/en.vtt");
        assert_eq!(media(&node, &vdata, &serde_json::json!({}), "s").unwrap_err().code, "LOGIN_REQUIRED");
    }
}
