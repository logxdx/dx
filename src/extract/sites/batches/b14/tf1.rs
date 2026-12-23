//! TF1+ (`tf1.fr/<channel>/<programme>/videos/<slug>.html`): the site's GraphQL API (a persisted query) names the
//! video's WAT stream id; WAT's `mediainfo.tf1.fr/mediainfocombo` answer gives the DASH or HLS manifest, or the reason
//! there is none (geo block, DRM, expired rights). Most programmes need a TF1 account (pass `--cookies`) and play only
//! in France. The site's firewall refuses some clients outright ("Malicious request detected"): answered BLOCKED.

use crate::extract::util::{date_from_unix, enc, host, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

/// (programme slug, video slug).
fn slugs(url: &str) -> Option<(String, String)> {
    if host(url) != "tf1.fr" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [_, program, "videos", file] => {
            let slug = file.strip_suffix(".html")?;
            (!slug.is_empty()).then(|| (program.to_string(), slug.to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    slugs(url).is_some()
}

/// The error a WAT `mediainfocombo` answer stands for, if it refuses.
fn wat_error(d: &Value) -> Option<ExtractError> {
    let media = &d["media"];
    let desc = jstr(media, &["error_desc"])?;
    let code = jstr(media, &["error_code"]).unwrap_or_default();
    Some(match code.as_str() {
        "GEOBLOCKED" => ExtractError::new("GEO_BLOCKED", format!("TF1: {desc} (this programme plays only in France; try --proxy)")),
        "DELIVERY_ERROR" => {
            let status = d["delivery"]["code"].as_u64();
            let why = jstr(d, &["delivery", "error"]);
            if matches!(status, Some(403 | 500)) && jstr(d, &["delivery", "country"]).is_some_and(|c| c != "FR") && why.as_deref() != Some("Ce contenu n'est plus disponible") {
                ExtractError::new("GEO_BLOCKED", format!("TF1: {} (try --proxy)", why.unwrap_or(desc)))
            } else if matches!(status, Some(403 | 500)) && why.is_none() {
                ExtractError::drm("TF1")
            } else {
                ExtractError::unavailable(format!("TF1: {}", why.map(|w| format!("{desc}: {w}")).unwrap_or(desc)))
            }
        }
        _ if desc.to_ascii_lowercase().contains("connect") || code.contains("LOGIN") || code.contains("AUTH") => {
            ExtractError::login(format!("TF1: {desc} (pass --cookies from a signed-in browser)"))
        }
        _ => ExtractError::unavailable(format!("TF1: {desc}")),
    })
}

/// Formats of a WAT answer: its delivery manifest (DASH or HLS).
fn wat_formats(d: &Value) -> Vec<Format> {
    let delivery = &d["delivery"];
    let Some(u) = jstr(delivery, &["url"]).filter(|u| u.starts_with("http")) else { return Vec::new() };
    match jstr(delivery, &["format"]).as_deref() {
        Some("dash" | "mpd") => vec![Format::dash("dash", &u.replace("://das-q1.tf1.fr/", "://das-q1-ssl.tf1.fr/"))],
        Some("hls") => vec![Format::hls("hls", &u)],
        _ => Vec::new(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (program, slug) = slugs(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let vars = serde_json::json!({"programSlug": program, "slug": slug}).to_string();
    let api = format!("https://www.tf1.fr/graphql/web?id=9b80783950b85247541dd1d851f9cc7fa36574af015621f853ab111a679ce26f&variables={}", enc(&vars));
    let mut req = http.client().get(&api).header("User-Agent", &http.user_agent).header("Accept", "application/json");
    if let Some(c) = http.cookie_header(&api) {
        req = req.header("Cookie", c);
    }
    let r = req.send().await.map_err(|e| ExtractError::new("NETWORK", format!("TF1: {e}")))?;
    let status = r.status().as_u16();
    let body = r.text().await.unwrap_or_default();
    if body.contains("Malicious request detected") {
        return Err(ExtractError::blocked("tf1.fr"));
    }
    let d: Value = serde_json::from_str(&body).map_err(|_| ExtractError::new("HTTP_STATUS", format!("TF1: the API answered {status}")))?;
    let video = &d["data"]["videoBySlug"];
    let wat_id = jstr(video, &["streamId"]).ok_or_else(|| ExtractError::unavailable("TF1: no such video"))?;
    let info = http.get_json(&format!("https://mediainfo.tf1.fr/mediainfocombo/{wat_id}?pver=5010000"), &[]).await?;
    if let Some(e) = wat_error(&info) {
        return Err(e);
    }
    let formats = wat_formats(&info);
    if formats.is_empty() {
        if info["delivery"]["drm"].as_bool() == Some(true) {
            return Err(ExtractError::drm("TF1"));
        }
        return Err(ExtractError::unavailable("TF1: no stream for this video"));
    }
    let deco = &video["decoration"];
    let thumbnails: Vec<Thumbnail> = deco["image"]["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some(Thumbnail { url: jstr(s, &["url"])?, width: s["width"].as_u64().map(|w| w as u32), height: None }))
        .collect();
    let ts = jstr(video, &["date"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: wat_id.clone(),
        title: jstr(video, &["title"]).or_else(|| jstr(&info, &["media", "title"])).unwrap_or(wat_id),
        extractor: "TF1".into(),
        webpage_url: url.to_string(),
        description: jstr(deco, &["description"]),
        channel: jstr(deco, &["programLabel"]),
        duration: video["publicPlayingInfos"]["duration"].as_f64().or_else(|| info["media"]["duration"].as_f64()),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: video["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["label"])).collect(),
        thumbnail: thumbnails.last().map(|t| t.url.clone()).or_else(|| jstr(&info, &["media", "preview"])),
        thumbnails,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_answers() {
        assert_eq!(
            slugs("https://www.tf1.fr/tmc/burger-quiz/videos/burger-quiz-du-19-aout-2023-s03-episode-21-85585666.html"),
            Some(("burger-quiz".into(), "burger-quiz-du-19-aout-2023-s03-episode-21-85585666".into()))
        );
        assert!(matches("http://www.tf1.fr/hd1/documentaire/videos/mylene-farmer-d-une-icone.html"));
        assert!(!matches("https://www.tf1.fr/tmc/burger-quiz/videos"));
        let geo = json!({"media":{"error_code":"GEOBLOCKED","error_desc":"Hors zone"}});
        assert_eq!(wat_error(&geo).unwrap().code, "GEO_BLOCKED");
        let gone = json!({"media":{"error_code":"DELIVERY_ERROR","error_desc":"Erreur dans le delivery"},"delivery":{"code":403,"error":"Ce contenu n'est plus disponible","country":"IN"}});
        assert_eq!(wat_error(&gone).unwrap().code, "VIDEO_UNAVAILABLE");
        let ok = json!({"media":{"title":"x"},"delivery":{"format":"dash","url":"https://das-q1.tf1.fr/a.mpd"}});
        assert!(wat_error(&ok).is_none());
        assert_eq!(wat_formats(&ok)[0].url, "https://das-q1-ssl.tf1.fr/a.mpd");
    }
}
