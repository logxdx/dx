//! Helpers shared by this batch's sites: regex lookups, and Kaltura entries on a Kaltura server other than
//! kaltura.com (dx's Kaltura extractor only talks to kaltura.com).

use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr};
use crate::extract::{ExtractError, Format, Http, Media, Result};
use regex::Regex;
use serde_json::{json, Value};

/// The first capture group of the first pattern in `pats` that matches `text`.
pub fn search(text: &str, pats: &[&str]) -> Option<String> {
    pats.iter().find_map(|p| Regex::new(p).ok()?.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()))
}

/// Like [`search`], HTML entities decoded and trimmed.
pub fn search_html(text: &str, pats: &[&str]) -> Option<String> {
    search(text, pats).map(|s| html_unescape(strip_tags(&s).trim())).filter(|s| !s.is_empty())
}

/// Every first capture group of `pat` in `text`.
pub fn find_all(text: &str, pat: &str) -> Vec<String> {
    Regex::new(pat)
        .map(|re| re.captures_iter(text).filter_map(|c| c.get(1)).map(|m| m.as_str().to_string()).collect())
        .unwrap_or_default()
}

/// `s` without HTML tags.
pub fn strip_tags(s: &str) -> String {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]*>").expect("valid regex")).replace_all(s, "").into_owned()
}

/// Kaltura entry `entry` of partner `partner`, read from the Kaltura server at `service` (yt-dlp's `service_url`):
/// every served flavor as a file and the HLS manifest.
pub async fn kaltura_entry(http: &Http, service: &str, partner: &str, entry: &str, extractor: &str, page: &str) -> Result<Media> {
    let ks = "{1:result:ks}";
    let req = json!({
        "apiVersion": "3.3.0", "clientTag": "html5:v3.1.0", "format": 1, "ks": "", "partnerId": partner,
        "1": {"expiry": 86400, "service": "session", "action": "startWidgetSession", "widgetId": format!("_{partner}")},
        "2": {"action": "list", "filter": {"redirectFromEntryId": entry}, "service": "baseentry", "ks": ks,
              "responseProfile": {"type": 1, "fields": "createdAt,dataUrl,duration,name,plays,thumbnailUrl,userId,description,tags"}},
        "3": {"action": "getbyentryid", "entryId": entry, "service": "flavorAsset", "ks": ks},
    });
    let d = http.post_json(&format!("{service}/api_v3/service/multirequest"), &req, &[]).await?;
    let parts = d.as_array().ok_or_else(|| ExtractError::parse("Kaltura: unexpected API answer"))?;
    if let Some(e) = parts.iter().find(|p| jstr(p, &["objectType"]).as_deref() == Some("KalturaAPIException")) {
        return Err(ExtractError::unavailable(format!("Kaltura: {}", jstr(e, &["message"]).unwrap_or_default())));
    }
    let info = parts.get(1).and_then(|p| p.pointer("/objects/0")).ok_or_else(|| ExtractError::unavailable("Kaltura: entry not found"))?;
    let data_url = jstr(info, &["dataUrl"]).ok_or_else(|| ExtractError::parse("Kaltura: entry without a data link"))?;
    let flavors: Vec<Value> = parts.get(2).and_then(Value::as_array).cloned().unwrap_or_default();
    let (formats, drm) = kaltura_formats(&data_url, &flavors);
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("Kaltura") } else { ExtractError::unavailable("Kaltura has no playable flavor for this entry") });
    }
    let ts = jnum(info, &["createdAt"]).map(|t| t as i64);
    Ok(Media {
        id: entry.to_string(),
        title: jstr(info, &["name"]).unwrap_or_else(|| entry.to_string()),
        extractor: extractor.into(),
        webpage_url: page.into(),
        description: jstr(info, &["description"]).map(|d| html_unescape(strip_tags(&d).trim())).filter(|d| !d.is_empty()),
        uploader_id: jstr(info, &["userId"]).filter(|u| u != "None"),
        duration: jnum(info, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(info, &["plays"]).or_else(|| jstr(info, &["plays"]).and_then(|p| p.parse().ok())).map(|x| x as u64),
        thumbnail: jstr(info, &["thumbnailUrl"]),
        tags: jstr(info, &["tags"]).map(|t| t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    })
}

/// Formats from an entry's `dataUrl` and its flavor assets; the second value tells whether a flavor was DRM'd.
fn kaltura_formats(data_url: &str, flavors: &[Value]) -> (Vec<Format>, bool) {
    let mut out = Vec::new();
    let mut drm = false;
    for f in flavors {
        if f.get("status").and_then(Value::as_i64) != Some(2) {
            continue;
        }
        let ext = jstr(f, &["fileExt"]).unwrap_or_default();
        if ext == "wvm" {
            drm = true;
            continue;
        }
        if ext == "chun" {
            continue;
        }
        let ext = if ext.is_empty() { "mp4".to_string() } else { ext };
        let Some(fid) = jstr(f, &["id"]) else { continue };
        let bitrate = jnum(f, &["bitrate"]);
        let original = f.get("isOriginal").and_then(Value::as_bool) == Some(true);
        let id = format!("{}{ext}-{}", if original { "source-" } else { "" }, bitrate.unwrap_or(0.0) as u64);
        let mut fm = Format::http(&id, &format!("{data_url}/flavorId/{fid}"), &ext);
        fm.tbr = bitrate.filter(|b| *b > 0.0);
        fm.fps = jnum(f, &["frameRate"]).filter(|x| *x > 0.0);
        fm.width = jnum(f, &["width"]).filter(|x| *x > 0.0).map(|x| x as u32);
        fm.height = jnum(f, &["height"]).filter(|x| *x > 0.0).map(|x| x as u32);
        fm.filesize_approx = jnum(f, &["size"]).map(|s| (s * 1024.0) as u64);
        let vcodec = jstr(f, &["videoCodecId"]).filter(|c| !c.is_empty());
        if vcodec.is_none() && fm.width.is_none() && fm.height.is_none() {
            fm = fm.audio_only("mp4a.40.2");
        } else {
            fm.vcodec = vcodec;
        }
        out.push(fm);
    }
    if data_url.contains("/playManifest/") {
        out.push(Format::hls("hls", &format!("{}/a.m3u8", data_url.replace("format/url", "format/applehttp"))));
    }
    (out, drm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(search("a id=12 b", &[r"nope(\d)", r"id=(\d+)"]).as_deref(), Some("12"));
        assert_eq!(search_html("<h1>A &amp; <b>B</b></h1>", &[r"(?s)<h1>(.+?)</h1>"]).as_deref(), Some("A & B"));
        assert_eq!(find_all(r#""/video/a" "/video/b""#, r#""(/video/[^"]+)""#), vec!["/video/a", "/video/b"]);
        let fl = vec![
            json!({"id":"0_a","status":2,"fileExt":"mp4","bitrate":467,"width":640,"height":360,"videoCodecId":"avc1"}),
            json!({"id":"0_b","status":2,"fileExt":"mp4","bitrate":2479,"width":1920,"height":1080,"isOriginal":true,"videoCodecId":"avc1"}),
            json!({"id":"0_c","status":1,"fileExt":"mp4"}),
        ];
        let (f, drm) = kaltura_formats("https://k/p/308/sp/30800/playManifest/entryId/0_x/format/url/protocol/https", &fl);
        assert!(!drm);
        assert_eq!(f.len(), 3);
        assert_eq!(f[1].format_id, "source-mp4-2479");
        assert!(f[2].url.ends_with("/format/applehttp/protocol/https/a.m3u8"));
    }
}
