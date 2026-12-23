//! TV5MONDE (`tv5monde.com/tv/video/<id>-<slug>`): the page's `video_player_loader` element carries the broadcast list
//! (`data-broadcast`: HLS, DASH, MP4 or a "deferred" asset resolved through `api.tv5monde.com` with the page's
//! token), metadata and captions. Programmes limited to some countries answer GEO_BLOCKED; tv5monde.com's Akamai edge
//! refuses some networks outright ("Access Denied"), which answers BLOCKED.

use super::common::{attrs, clean_html, element_by_class, element_html_by_class, media, search};
use crate::extract::util::{date_from_unix, enc, jnum, jstr, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Subtitle};
use serde_json::Value;

fn display_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?tv5monde\.com/tv/video/([^/?#]+)"])
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

fn blocked(e: ExtractError) -> ExtractError {
    match e.code {
        "HTTP_FORBIDDEN" => ExtractError::blocked("tv5monde.com"),
        _ => e,
    }
}

/// The format of one broadcast file (not a deferred one).
fn file_format(v_url: &str, fmt: Option<&str>) -> Format {
    let kind = fmt.map(str::to_string).or_else(|| url_ext(v_url)).unwrap_or_default();
    match kind.as_str() {
        "m3u8" => Format::hls("hls", v_url),
        "mpd" => Format::dash("dash", v_url),
        k => Format::http(if k.is_empty() { "http" } else { k }, v_url, "mp4"),
    }
}

/// The material id (`ABCDEFGHIJ_6D4BA7b`) in a resolved asset link.
fn material_id(u: &str) -> Option<String> {
    search(u, &[r"materials/([\da-zA-Z]{10}_[\da-fA-F]{7})/"])
}

async fn process(http: &Http, files: &Value, formats: &mut Vec<Format>, vid: &mut Option<String>, depth: u8) {
    for f in files.as_array().into_iter().flatten() {
        let Some(u) = jstr(f, &["url"]) else { continue };
        if jstr(f, &["type"]).as_deref() == Some("application/deferred") {
            let Some(token) = jstr(f, &["token"]) else { continue };
            if depth > 2 {
                continue;
            }
            let auth = format!("Bearer {token}");
            let Ok(d) = http
                .get_json(&format!("https://api.tv5monde.com/player/asset/{}/resolve?condenseKS=true", enc(&u)), &[("Authorization", auth.as_str())])
                .await
            else {
                continue;
            };
            if let Some(r) = jstr(&d, &["0", "url"]) {
                if let Some(m) = material_id(&r) {
                    *vid = Some(m);
                }
                Box::pin(process(http, &d, formats, vid, depth + 1)).await;
            }
            continue;
        }
        let fmt = jstr(f, &["format"]);
        formats.push(file_format(&u, fmt.as_deref()));
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(blocked)?;
    if page.contains(">Ce programme n'est malheureusement pas disponible pour votre zone géographique.<") {
        return Err(ExtractError::new("GEO_BLOCKED", "TV5MONDE: this programme is not available in your country"));
    }
    let tag = search(&page, &[r#"(<[^>]+class="video_player_loader"[^>]+>)"#]).ok_or_else(|| ExtractError::parse("TV5MONDE: no video player in the page"))?;
    let a = attrs(&tag);
    let files: Value = a.get("data-broadcast").and_then(|b| serde_json::from_str(b).ok()).unwrap_or(Value::Null);
    let mut formats = Vec::new();
    let mut vid = None;
    process(http, &files, &mut formats, &mut vid, 0).await;
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TV5MONDE: no playable stream"));
    }
    let meta: Value = a.get("data-metadata").and_then(|b| serde_json::from_str(b).ok()).unwrap_or(Value::Null);
    let c = &meta["content"];
    let id = vid
        .or_else(|| search(&page, &[r#"data-guid=["']([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})"#, r#"id_contenu["']\s:\s*(\d+)"#]))
        .unwrap_or_else(|| display.clone());
    let title = element_by_class(&page, "main-title").map(|t| clean_html(&t)).filter(|t| !t.is_empty()).or_else(|| jstr(c, &["title"])).unwrap_or_else(|| display.clone());
    let mut m = media("TV5MONDE", &id, &title, url);
    m.description = element_html_by_class(&page, "ep-summary").and_then(|s| element_by_class(&s, "text")).map(|t| clean_html(&t)).filter(|t| !t.is_empty());
    m.thumbnail = a.get("data-image").filter(|u| u.starts_with("http")).cloned();
    m.timestamp = jnum(c, &["publishDate_ts"]).map(|t| t as i64);
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = jnum(c, &["duration"]);
    m.channel = jstr(c, &["series"]);
    if let Some(caps) = a.get("data-captions").and_then(|b| serde_json::from_str::<Value>(b).ok()) {
        for f in caps["files"].as_array().into_iter().flatten() {
            let Some(u) = jstr(f, &["file"]).filter(|u| u.starts_with("http")) else { continue };
            let lang = jstr(f, &["label"]).unwrap_or_else(|| "fra".into());
            m.subtitles.entry(lang).or_default().push(Subtitle { ext: url_ext(&u).unwrap_or_else(|| "vtt".into()), url: u, name: None });
        }
    }
    m.formats = formats;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_parsing() {
        assert_eq!(
            display_id("https://www.tv5monde.com/tv/video/70402-tv5monde-le-journal-edition-du-08-05-24-11h").as_deref(),
            Some("70402-tv5monde-le-journal-edition-du-08-05-24-11h")
        );
        assert!(display_id("https://www.tv5mondeplus.com/fr/x").is_none());
        assert_eq!(material_id("https://cdn/materials/LgQFrOCNsc_6D4BA7b/hls/master.m3u8").as_deref(), Some("LgQFrOCNsc_6D4BA7b"));
        assert_eq!(file_format("https://a/b.m3u8", None).protocol, crate::extract::Protocol::M3u8);
        assert_eq!(file_format("https://a/b", Some("mpd")).protocol, crate::extract::Protocol::Dash);
        let page = r#"<div class="video_player_loader" data-broadcast='[{"url":"https://a/m.m3u8"}]' data-image="https://psi/x.jpg" data-metadata='{"content":{"title":"T","duration":854}}'></div>"#;
        let tag = search(page, &[r#"(<[^>]+class="video_player_loader"[^>]+>)"#]).unwrap();
        let a = attrs(&tag);
        let b: Value = serde_json::from_str(&a["data-broadcast"]).unwrap();
        assert_eq!(jstr(&b, &["0", "url"]).as_deref(), Some("https://a/m.m3u8"));
        assert_eq!(a["data-image"], "https://psi/x.jpg");
    }
}
