//! WAT, TF1's player (`wat.tv/video/<slug>-<base-36 id>_<x>_.html`, and `wat:<id>` links other extractors hand
//! over): `mediainfo.tf1.fr/mediainfocombo/<id>` gives the title and the DASH or HLS manifest, or the reason there is
//! none (geo block outside France, DRM, expired rights); `wat.tv/get/webhtml/<id>` is the older fallback. The WAT
//! answer helpers are copied from b14's TF1 (private there).

use crate::extract::util::{date_from_iso, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

/// The id as written in the link (decimal or base 36).
fn raw_id(url: &str) -> Option<String> {
    if let Some(id) = url.strip_prefix("wat:") {
        return (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())).then(|| id.to_string());
    }
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || !matches!(u.host_str()?, "wat.tv" | "www.wat.tv") {
        return None;
    }
    let rest = u.path().strip_prefix("/video/")?;
    let tail = &rest[rest.rfind('-')? + 1..];
    let id: String = tail.chars().take_while(|c| c.is_ascii_digit() || c.is_ascii_lowercase()).collect();
    (!id.is_empty()).then_some(id)
}

/// The numeric media id: long decimal ids are used as they are, others are base 36.
fn media_id(raw: &str) -> Option<String> {
    if raw.len() > 6 && raw.chars().all(|c| c.is_ascii_digit()) {
        return Some(raw.to_string());
    }
    u64::from_str_radix(raw, 36).ok().map(|n| n.to_string())
}

pub fn matches(url: &str) -> bool {
    raw_id(url).is_some()
}

/// The error a WAT `mediainfocombo` answer stands for, if it refuses.
fn wat_error(d: &Value) -> Option<ExtractError> {
    let media = &d["media"];
    let desc = jstr(media, &["error_desc"])?;
    let code = jstr(media, &["error_code"]).unwrap_or_default();
    Some(match code.as_str() {
        "GEOBLOCKED" => ExtractError::new("GEO_BLOCKED", format!("WAT: {desc} (this video plays only in France; try --proxy)")),
        "DELIVERY_ERROR" => {
            let status = d["delivery"]["code"].as_u64();
            let why = jstr(d, &["delivery", "error"]);
            if matches!(status, Some(403 | 500))
                && jstr(d, &["delivery", "country"]).is_some_and(|c| c != "FR")
                && why.as_deref() != Some("Ce contenu n'est plus disponible")
            {
                ExtractError::new("GEO_BLOCKED", format!("WAT: {} (try --proxy)", why.unwrap_or(desc)))
            } else if matches!(status, Some(403 | 500)) && why.is_none() {
                ExtractError::drm("WAT")
            } else {
                ExtractError::unavailable(format!("WAT: {}", why.map(|w| format!("{desc}: {w}")).unwrap_or(desc)))
            }
        }
        _ => ExtractError::unavailable(format!("WAT: {desc}")),
    })
}

/// Formats of a manifest map (`{"dash": url, "hls": url}` or a `delivery` object's format/url).
fn manifest_formats(pairs: &[(String, String)]) -> Vec<Format> {
    let mut out = Vec::new();
    for (kind, u) in pairs {
        if !u.starts_with("http") {
            continue;
        }
        match kind.as_str() {
            "dash" | "mpd" => out.push(Format::dash("dash", &u.replace("://das-q1.tf1.fr/", "://das-q1-ssl.tf1.fr/"))),
            "hls" => out.push(Format::hls("hls", u)),
            _ => {}
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let raw = raw_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let id = media_id(&raw).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://mediainfo.tf1.fr/mediainfocombo/{id}?pver=5010000"), &[]).await?;
    if let Some(e) = wat_error(&d) {
        return Err(e);
    }
    let media = &d["media"];
    let delivery = &d["delivery"];
    let mut formats = manifest_formats(&[(jstr(delivery, &["format"]).unwrap_or_default(), jstr(delivery, &["url"]).unwrap_or_default())]);
    if formats.is_empty() {
        if delivery["drm"].as_bool() == Some(true) {
            return Err(ExtractError::drm("WAT"));
        }
        if let Ok(m) = http.get_json(&format!("http://www.wat.tv/get/webhtml/{id}"), &[]).await {
            let pairs: Vec<(String, String)> =
                m.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
            formats = manifest_formats(&pairs);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("WAT: no stream for this video"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(media, &["title"]).unwrap_or(id),
        extractor: "wat.tv".into(),
        webpage_url: url.to_string(),
        thumbnail: jstr(media, &["preview"]),
        duration: media["duration"].as_f64(),
        upload_date: d["mediametrie"]["chapters"][0]["estatS4"].as_str().and_then(date_from_iso),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_and_answers() {
        assert_eq!(raw_id("http://www.wat.tv/video/soupe-figues-l-orange-aux-epices-6z1uz_2hvf7_.html").as_deref(), Some("6z1uz"));
        assert_eq!(media_id("6z1uz").as_deref(), Some("11713067"));
        assert_eq!(media_id(&raw_id("http://www.wat.tv/video/gregory-lemarchal-voix-ange-6z1v7_6ygkj_.html").unwrap()).as_deref(), Some("11713075"));
        assert_eq!(raw_id("wat:14010600").as_deref(), Some("14010600"));
        assert_eq!(media_id("14010600").as_deref(), Some("14010600"));
        assert!(!matches("https://www.wat.tv/"));
        let geo = json!({"media":{"error_code":"GEOBLOCKED","error_desc":"Hors zone"}});
        assert_eq!(wat_error(&geo).unwrap().code, "GEO_BLOCKED");
        let deliv = json!({"media":{"error_code":"DELIVERY_ERROR","error_desc":"Erreur dans le delivery"},"delivery":{"code":403,"error":"Pas dispo","country":"IN"}});
        assert_eq!(wat_error(&deliv).unwrap().code, "GEO_BLOCKED");
        let f = manifest_formats(&[("dash".into(), "https://das-q1.tf1.fr/a.mpd".into()), ("hls".into(), "https://h/a.m3u8".into()), ("mp4".into(), "x".into())]);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].url, "https://das-q1-ssl.tf1.fr/a.mpd");
    }
}
