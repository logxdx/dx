//! Kaltura players (`kaltura.com/index.php/kwidget/.../wid/_<partner>/.../entry_id/<id>`, `.../extwidget/preview/...`,
//! `cdnapisec.kaltura.com/p/<partner>/.../embedIframeJs/...?entry_id=<id>`, `html5lib/.../mwEmbedFrame.php/...`),
//! through the widget session API the player uses: every flavor (rendition) as a file, the HLS manifest, captions.
//! Pages with a `kWidget.embed({...})` player or a Kaltura iframe are sent here by the generic extractor.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const SERVICE: &str = "https://cdnapisec.kaltura.com";

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// The link dx uses for entry `entry` of partner `partner`.
pub fn canonical(partner: &str, entry: &str) -> String {
    format!("https://www.kaltura.com/index.php/extwidget/preview/partner_id/{partner}/entry_id/{entry}")
}

/// (partner id, entry id).
fn ids(url: &str) -> Option<(String, String)> {
    let h = host(url);
    if !(h == "kaltura.com" || h.ends_with(".kaltura.com")) {
        return None;
    }
    let p = path_parts(url);
    let in_path = |key: &str| p.iter().position(|s| s == key).and_then(|i| p.get(i + 1)).cloned();
    let num = |s: String| Some(s.trim_start_matches('_').to_string()).filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    let partner = in_path("partner_id")
        .or_else(|| in_path("p"))
        .and_then(num)
        .or_else(|| query_param(url, "partner_id").and_then(num))
        .or_else(|| in_path("wid").and_then(num))
        .or_else(|| query_param(url, "wid").and_then(num))?;
    let entry = query_param(url, "entry_id").or_else(|| in_path("entry_id"))?;
    let ok = entry.len() >= 5 && entry.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then_some((partner, entry))
}

fn request(partner: &str, entry: &str) -> Value {
    let ks = "{1:result:ks}";
    json!({
        "apiVersion": "3.3.0", "clientTag": "html5:v3.1.0", "format": 1, "ks": "", "partnerId": partner,
        "1": {"expiry": 86400, "service": "session", "action": "startWidgetSession", "widgetId": format!("_{partner}")},
        "2": {"action": "list", "filter": {"redirectFromEntryId": entry}, "service": "baseentry", "ks": ks,
              "responseProfile": {"type": 1, "fields": "createdAt,dataUrl,duration,name,plays,thumbnailUrl,userId,description,tags"}},
        "3": {"action": "getbyentryid", "entryId": entry, "service": "flavorAsset", "ks": ks},
        "4": {"action": "list", "filter:entryIdEqual": entry, "service": "caption_captionasset", "ks": ks},
    })
}

/// Formats from the entry's `dataUrl` and its flavor assets; the second value tells whether any flavor was DRM'd.
fn formats_from(data_url: &str, flavors: &[Value]) -> (Vec<Format>, bool) {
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
        let ext = if !ext.is_empty() {
            ext
        } else if jstr(f, &["containerFormat"]).as_deref() == Some("qt") {
            "mov".into()
        } else {
            "mp4".into()
        };
        let Some(fid) = jstr(f, &["id"]) else { continue };
        let bitrate = jnum(f, &["bitrate"]);
        // The uploaded original is `source-...`: `extract` keeps it only when it is served (yt-dlp's `_is_valid_url`).
        let original = f.get("isOriginal").and_then(Value::as_bool) == Some(true);
        let id = format!("{}{ext}-{}", if original { "source-" } else { "" }, bitrate.unwrap_or(0.0) as u64);
        let mut fm = Format::http(&id, &format!("{data_url}/flavorId/{fid}"), &ext);
        fm.tbr = bitrate.filter(|b| *b > 0.0);
        fm.fps = jnum(f, &["frameRate"]).filter(|x| *x > 0.0);
        fm.width = jnum(f, &["width"]).filter(|x| *x > 0.0).map(|x| x as u32);
        fm.height = jnum(f, &["height"]).filter(|x| *x > 0.0).map(|x| x as u32);
        fm.filesize_approx = jnum(f, &["size"]).map(|s| (s * 1024.0) as u64);
        // Audio-only: no video codec and no picture (a frame rate of 0, or none at all and no size; UN Web TV's
        // per-language tracks send neither), which would otherwise be `worst`'s pick as a video of unknown size.
        let no_picture = jnum(f, &["frameRate"]).unwrap_or(0.0) == 0.0 && fm.width.is_none() && fm.height.is_none();
        let vcodec = jstr(f, &["videoCodecId"]).filter(|c| !c.is_empty());
        if vcodec.is_none() && (jnum(f, &["frameRate"]) == Some(0.0) || no_picture) {
            fm = fm.audio_only("mp4a.40.2");
            fm.language = jstr(f, &["languageCode"]).or_else(|| jstr(f, &["language"])).filter(|l| !l.is_empty() && l != "Undefined");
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

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (partner, entry) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.post_json(&format!("{SERVICE}/api_v3/service/multirequest"), &request(&partner, &entry), &[]).await?;
    let parts = d.as_array().ok_or_else(|| ExtractError::parse("Kaltura: unexpected API answer"))?;
    if let Some(e) = parts.iter().find(|p| jstr(p, &["objectType"]).as_deref() == Some("KalturaAPIException")) {
        return Err(ExtractError::unavailable(format!("Kaltura: {}", jstr(e, &["message"]).unwrap_or_default())));
    }
    let info = parts.get(1).and_then(|p| p.pointer("/objects/0")).ok_or_else(|| ExtractError::unavailable("Kaltura: entry not found"))?;
    let data_url = jstr(info, &["dataUrl"]).ok_or_else(|| ExtractError::parse("Kaltura: entry without a data link"))?;
    let flavors: Vec<Value> = parts.get(2).and_then(Value::as_array).cloned().unwrap_or_default();
    let (mut formats, drm) = formats_from(&data_url, &flavors);
    // The original is often not served. It ranks by its own size and resolution like any flavor (a lower preference
    // would make it `worst`'s pick although it is the largest file), so one that doesn't answer is dropped here.
    let mut served = Vec::with_capacity(formats.len());
    for f in formats.drain(..) {
        if !f.format_id.starts_with("source-") || http.probe(&f.url, &[]).await.is_ok() {
            served.push(f);
        }
    }
    let formats = served;
    if formats.is_empty() {
        return Err(if drm { ExtractError::drm("Kaltura") } else { ExtractError::unavailable("Kaltura has no playable flavor for this entry") });
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in parts.get(3).and_then(|p| p["objects"].as_array()).into_iter().flatten() {
        if c.get("status").and_then(Value::as_i64) != Some(2) {
            continue;
        }
        let Some(cid) = jstr(c, &["id"]) else { continue };
        let lang = jstr(c, &["languageCode"]).or_else(|| jstr(c, &["language"])).unwrap_or_else(|| "und".into());
        let ext = jstr(c, &["fileExt"]).unwrap_or_else(|| match jnum(c, &["format"]).map(|x| x as i64) {
            Some(1) => "srt".into(),
            Some(3) => "vtt".into(),
            _ => "ttml".into(),
        });
        let url = format!("{SERVICE}/api_v3/service/caption_captionasset/action/serve/captionAssetId/{cid}");
        subtitles.entry(lang).or_default().push(Subtitle { url, ext, name: jstr(c, &["label"]) });
    }
    let ts = jnum(info, &["createdAt"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: entry.clone(),
        title: jstr(info, &["name"]).unwrap_or_else(|| entry.clone()),
        extractor: "kaltura".into(),
        webpage_url: canonical(&partner, &entry),
        description: jstr(info, &["description"]),
        uploader_id: jstr(info, &["userId"]).filter(|u| u != "None"),
        duration: jnum(info, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(info, &["plays"]).map(|x| x as u64),
        thumbnail: jstr(info, &["thumbnailUrl"]),
        tags: jstr(info, &["tags"]).map(|t| t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_from_embed_links() {
        let want = Some(("1770401".to_string(), "0_58u8kme7".to_string()));
        assert_eq!(ids("https://www.kaltura.com/index.php/extwidget/preview/partner_id/1770401/uiconf_id/37307382/entry_id/0_58u8kme7/embed/iframe?&flashvars[streamerType]=auto"), want);
        assert_eq!(ids(&canonical("1770401", "0_58u8kme7")), want);
        assert_eq!(ids("https://cdnapisec.kaltura.com/index.php/kwidget/wid/_557781/uiconf_id/22845202/entry_id/1_plr1syf3"), Some(("557781".into(), "1_plr1syf3".into())));
        assert_eq!(
            ids("https://cdnapisec.kaltura.com/html5/html5lib/v2.30.2/mwEmbedFrame.php/p/1337/uiconf_id/20540612/entry_id/1_sf5ovm7u?wid=_243342"),
            Some(("1337".into(), "1_sf5ovm7u".into()))
        );
        assert_eq!(
            ids("https://cdnapisec.kaltura.com/p/2019031/sp/201903100/embedIframeJs/uiconf_id/40436601/partner_id/2019031?iframeembed=true&entry_id=1_abcdef"),
            Some(("2019031".into(), "1_abcdef".into()))
        );
        assert_eq!(ids("https://www.kaltura.com/company"), None);
        let fl = vec![
            serde_json::json!({"id":"0_a","status":2,"fileExt":"mp4","bitrate":467,"width":640,"height":360,"frameRate":29.97,"videoCodecId":"avc1","size":300}),
            serde_json::json!({"id":"0_b","status":2,"fileExt":"wvm"}),
            serde_json::json!({"id":"0_c","status":1,"fileExt":"mp4"}),
            serde_json::json!({"id":"0_d","status":2,"fileExt":"mp4","bitrate":9000,"width":1920,"height":1080,"isOriginal":true,"videoCodecId":"avc1"}),
            serde_json::json!({"id":"0_e","status":2,"fileExt":"mp4","bitrate":66,"language":"French"}),
        ];
        let (f, drm) = formats_from("https://c/p/1/sp/100/playManifest/entryId/0_x/format/url/protocol/https", &fl);
        assert!(drm);
        assert_eq!(f[0].url, "https://c/p/1/sp/100/playManifest/entryId/0_x/format/url/protocol/https/flavorId/0_a");
        // The original keeps its own rank (no lower preference), so `worst` takes the 360p transcode.
        assert_eq!((f[1].format_id.as_str(), f[1].preference), ("source-mp4-9000", None));
        assert!(f[2].is_audio_only() && f[2].language.as_deref() == Some("French"));
        assert_eq!(f[3].url, "https://c/p/1/sp/100/playManifest/entryId/0_x/format/applehttp/protocol/https/a.m3u8");
        // (The HLS master is expanded into its variants before selection in a real run.)
        let worst = crate::extract::select::select_sorted(&f[..3], "worst", false, None).unwrap();
        assert!(matches!(worst, crate::extract::select::Pick::One(0)), "{worst:?}");
    }
}
