//! MediaStream (`mdstrm.com/embed/<id>`, `mdstrm.com/live-stream/<id>`) and Win Sports (`winsports.co/videos/<slug>`),
//! as yt-dlp's MediaStream and WinSportsVideo: the embed page's `window.MDSTRM.OPTIONS` lists the HLS, DASH and MP4
//! sources; the HLS link takes the page's `MDSTRMUID`/`SID`/`PID`/`VERSION` values. A Win Sports page names its
//! MediaStream embed in its Drupal settings or its VideoObject JSON-LD.

use super::common::{rx, search};
use crate::extract::util::{json_after_re, json_ld, jstr, meta, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const EMBED: &str = "https://mdstrm.com/embed";

enum Kind {
    Embed { path: String, id: String },
    WinSports,
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://mdstrm\.com/(embed|live-stream)/(\w+)").captures(url) {
        return Some(Kind::Embed { path: c[1].to_string(), id: c[2].to_string() });
    }
    rx(r"^https?://www\.winsports\.co/videos/[\w-]+").is_match(url).then_some(Kind::WinSports)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The MediaStream embeds a page carries (yt-dlp's `_extract_mediastream_urls`).
fn embeds(page: &str) -> Vec<String> {
    let mut out = Vec::new();
    let base = r"https?://mdstrm\.com/(?:embed|live-stream)/\w+";
    for ld in json_ld(page) {
        let items: Vec<Value> = match ld.get("@graph").and_then(|g| g.as_array()) {
            Some(g) => g.clone(),
            None => vec![ld],
        };
        for it in items.iter().filter(|i| jstr(i, &["@type"]).as_deref() == Some("VideoObject")) {
            for k in ["embedUrl", "contentUrl"] {
                if let Some(u) = jstr(it, &[k]).filter(|u| rx(&format!("^{base}")).is_match(u)) {
                    out.push(u);
                }
            }
        }
    }
    // JSON-LD whose script type is written `application/ld&#x2B;json` (Win Sports), which the JSON-LD reader skips.
    for c in rx(&format!(r#""(?:embedUrl|contentUrl)"\s*:\s*"({base})""#)).captures_iter(page) {
        out.push(c[1].to_string());
    }
    for c in rx(r#"<script[^>]+>[^>]*playerMdStream\.mdstreamVideo\(\s*['"](\w+)"#).captures_iter(page) {
        out.push(format!("{EMBED}/{}", &c[1]));
    }
    for c in rx(&format!(r#"<iframe[^>]+\bsrc="({base})"#)).captures_iter(page) {
        out.push(c[1].to_string());
    }
    for c in rx(r#"<(?:div|ps-mediastream)[^>]+class="[^"]*MediaStreamVideoPlayer[^"]*"[^>]+data-video-id="(\w+)"(?:\s*data-video-type="([^"]+))?"#).captures_iter(page) {
        let ty = if c.get(2).map(|m| m.as_str()) == Some("live") { "live-stream" } else { "embed" };
        out.push(format!("https://mdstrm.com/{ty}/{}", &c[1]));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|u| seen.insert(u.clone()));
    out
}

const GEO_MESSAGES: [&str; 4] = [
    "Debido a tu ubicación no puedes ver el contenido",
    "You are not allowed to watch this video: Geo Fencing Restriction",
    "Este contenido no está disponible en tu zona geográfica.",
    "El contenido sólo está disponible dentro de",
];

async fn embed(http: &Http, url: &str, path: &str, id: &str, title_override: Option<String>) -> Result<Extracted> {
    let page_url = format!("https://mdstrm.com/{path}/{id}");
    let fetch = if url.starts_with("https://mdstrm.com/") || url.starts_with("http://mdstrm.com/") { url.to_string() } else { page_url.clone() };
    let (_, page) = http.get_text(&fetch, &[]).await?;
    if GEO_MESSAGES.iter().any(|m| page.contains(m)) {
        return Err(ExtractError::new("GEO_BLOCKED", "MediaStream: this video is not available from your location"));
    }
    let cfg = json_after_re(&page, &rx(r"window\.MDSTRM\.OPTIONS\s*=")).or_else(|| json_after_re(&page, &rx(r"MDSTRM\.OPTIONS\s*=")))
        .ok_or_else(|| ExtractError::parse("MediaStream: no player options in the embed page"))?;
    let mut formats = Vec::new();
    if let Some(src) = cfg.get("src").and_then(|s| s.as_object()) {
        for (kind, v) in src {
            let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
            match kind.as_str() {
                "hls" => {
                    let mut q = vec![("at".to_string(), "web-app".to_string())];
                    if let Some(t) = query_param(url, "access_token") {
                        q.push(("access_token".into(), t));
                    }
                    for (name, key) in [("MDSTRMUID", "uid"), ("MDSTRMSID", "sid"), ("MDSTRMPID", "pid"), ("VERSION", "av")] {
                        if let Some(v) = search(&page, &[&format!(r#"window\.{name}\s*=\s*["']([^"']+)["'];"#)]) {
                            q.push((key.into(), v));
                        }
                    }
                    let qs: String = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(q).finish();
                    let sep = if u.contains('?') { '&' } else { '?' };
                    formats.push(Format::hls("hls", &format!("{u}{sep}{qs}")));
                }
                "mpd" => formats.push(Format::dash("dash", u)),
                other => {
                    let ext = crate::extract::util::url_ext(u).unwrap_or_else(|| "mp4".into());
                    formats.push(Format::http(other, u, &ext));
                }
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MediaStream: the player lists no sources"));
    }
    let is_live = jstr(&cfg, &["type"]).as_deref() == Some("live");
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: title_override.or_else(|| meta(&page, &["og:title"])).or_else(|| jstr(&cfg, &["title"])).unwrap_or_else(|| id.to_string()),
        extractor: "mediastream".into(),
        webpage_url: if url.contains("mdstrm.com/") { page_url } else { url.to_string() },
        description: meta(&page, &["og:description"]),
        thumbnail: meta(&page, &["og:image"]).or_else(|| jstr(&cfg, &["poster"])),
        duration: cfg.get("duration").and_then(|d| d.as_f64()),
        is_live: Some(is_live),
        formats,
        ..Default::default()
    }))
}

async fn winsports(http: &Http, url: &str) -> Result<Extracted> {
    let (_, page) = http.get_text(url, &[]).await?;
    let settings = json_after_re(&page, &rx(r#"<script\s*[^>]+data-drupal-selector="drupal-settings-json">"#)).unwrap_or(Value::Null);
    let from_settings = settings
        .pointer("/settings/mediastream_formatter")
        .and_then(|m| m.as_object())
        .and_then(|m| m.values().find_map(|v| jstr(v, &["mediastream_id"])))
        .or_else(|| jstr(&settings, &["url"]));
    let target = from_settings
        .map(|s| if s.starts_with("http") { s } else { format!("{EMBED}/{s}") })
        .or_else(|| embeds(&page).into_iter().next())
        .ok_or_else(|| ExtractError::unavailable("Win Sports: no MediaStream embed on this page"))?;
    let title = json_ld(&page)
        .into_iter()
        .flat_map(|ld| match ld.get("@graph").and_then(|g| g.as_array()) {
            Some(g) => g.clone(),
            None => vec![ld],
        })
        .find(|i| jstr(i, &["@type"]).as_deref() == Some("VideoObject"))
        .and_then(|v| jstr(&v, &["name"]))
        .or_else(|| meta(&page, &["og:title"]))
        .map(|t| super::common::clean_html(t.trim_end_matches("| Win Sports")).trim().to_string());
    let Some(Kind::Embed { path, id }) = kind(&target) else {
        return Ok(Extracted::Url { url: target });
    };
    embed(http, &target, &path, &id, title).await
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Embed { path, id } => embed(http, url, &path, &id, None).await,
        Kind::WinSports => winsports(http, url).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches!(kind("https://mdstrm.com/embed/6318e3f1d1d316083ae48831"), Some(Kind::Embed { id, .. }) if id == "6318e3f1d1d316083ae48831"));
        assert!(matches!(kind("https://mdstrm.com/live-stream/61b1e28e4ae4c4b9b4ef5c3c"), Some(Kind::Embed { path, .. }) if path == "live-stream"));
        assert!(matches("https://www.winsports.co/videos/observa-aqui-los-goles-del-empate-entre-tolima-y-nacional-60548"));
        assert!(!matches("https://mdstrm.com/video/6318e3f1d1d316083ae48831.m3u8"));
        assert!(!matches("https://www.winsports.co/"));
    }

    #[test]
    fn page_embeds() {
        let page = r#"<script type="application/ld+json">{"@type":"VideoObject","embedUrl":"https://mdstrm.com/embed/62dc8357162c4b0821fcfb3c"}</script>
            <iframe width="1" src="https://mdstrm.com/embed/62dc8357162c4b0821fcfb3c"></iframe>
            <div class="x MediaStreamVideoPlayer y" data-video-id="abc123" data-video-type="live"></div>"#;
        assert_eq!(embeds(page), vec!["https://mdstrm.com/embed/62dc8357162c4b0821fcfb3c", "https://mdstrm.com/live-stream/abc123"]);
    }
}
