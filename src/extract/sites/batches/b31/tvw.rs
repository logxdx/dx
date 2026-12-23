//! TVW, Washington State's public affairs network: videos (`tvw.org/video/<slug>/`, `tvw.org/watch?eventID=<id>`)
//! through the Invintus event API with the public embedder key its player uses; news articles
//! (`tvw.org/<yyyy>/<mm>/<slug>/`) list their Invintus players as a playlist; TV channels (`tvw.org/tvchannels/<name>/`)
//! are the 24/7 live HLS stream of the page's persistent player.

use super::common::{clean_html, find_all, search};
use crate::extract::util::{html_unescape, jstr, meta, path_parts, query_param, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::{json, Value};

/// The key the Invintus web player sends with `authorization: embedder`.
const EMBED_KEY: &str = "7WhiEBzijpritypp8bqcU7pfU9uicDR";

#[derive(Debug, PartialEq)]
enum Kind {
    Video(String),
    News(String),
    Channel(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "tvw.org" {
        return None;
    }
    let p = path_parts(url);
    let digits = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_digit());
    match p.as_slice() {
        [v, slug, ..] if v == "video" => Some(Kind::Video(slug.clone())),
        [w] if w == "watch" => query_param(url, "eventID").filter(|e| digits(e, e.len()) && !e.is_empty()).map(Kind::Video),
        [y, m, slug, ..] if digits(y, 4) && digits(m, 2) => Some(Kind::News(slug.clone())),
        [t, name, ..] if t == "tvchannels" => Some(Kind::Channel(name.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn title_of(html: &str) -> Option<String> {
    meta(html, &["og:title"]).map(|t| t.trim_end_matches(" - TVW").to_string())
}

fn event_media(d: &Value, id: &str, display: &str, url: &str, html: &str) -> Result<Media> {
    let mut formats: Vec<Format> = Vec::new();
    for u in d["streamingURIs"].as_object().map(|o| o.values().collect::<Vec<_>>()).or_else(|| d["streamingURIs"].as_array().map(|a| a.iter().collect())).unwrap_or_default() {
        if let Some(u) = u.as_str().filter(|u| u.starts_with("http")) {
            if !formats.iter().any(|f| f.url == u) {
                formats.push(Format::hls(&format!("hls-{}", formats.len()), u));
            }
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TVW: no stream for this event yet"));
    }
    let mut subtitles = std::collections::BTreeMap::new();
    if let Some(c) = jstr(d, &["captionPath"]).filter(|u| u.starts_with("http")) {
        subtitles.insert("en".to_string(), vec![Subtitle { url: c, ext: "vtt".into(), name: None }]);
    }
    let ts = jstr(d, &["startDateTime"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(d, &["title"]).or_else(|| title_of(html)).unwrap_or_else(|| display.to_string()),
        extractor: "tvw".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["description"]).and_then(|x| clean_html(&x)).or_else(|| meta(html, &["og:description"])),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        tags: d["categories"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect(),
        is_live: Some(d["eventStatus"].as_str() == Some("live")),
        formats,
        subtitles,
        ..Default::default()
    })
}

/// The live stream link in a TV channel page's persistent player iframe (`encoder={"live247URI": ...}`).
fn channel_stream(html: &str) -> Option<String> {
    let tag = search(html, &[r#"(<iframe[^>]*\bid="invintus-persistent-stream-frame"[^>]*>)"#])?;
    let src = html_unescape(&search(&tag, &[r#"\bsrc="([^"]+)""#])?);
    let enc = query_param(&src, "encoder")?;
    let v: Value = serde_json::from_str(&enc).ok()?;
    jstr(&v, &["live247URI"]).filter(|u| u.starts_with("http"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(display) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let client = meta(&html, &["clientid"]).ok_or_else(|| ExtractError::parse("TVW: no Invintus client id on the page"))?;
            let event = meta(&html, &["eventid"]).ok_or_else(|| ExtractError::unavailable("TVW: no video on this page"))?;
            let v = http
                .post_json(
                    "https://api.v3.invintus.com/v2/Event/getDetailed",
                    &json!({"clientID": client, "eventID": event, "showStreams": true}),
                    &[("authorization", "embedder"), ("wsc-api-key", EMBED_KEY)],
                )
                .await?;
            if v["errors"]["hasError"].as_bool() == Some(true) {
                return Err(ExtractError::unavailable(format!("TVW: {}", jstr(&v, &["errors", "message"]).unwrap_or_else(|| "event not found".into()))));
            }
            Ok(Extracted::Video(event_media(&v["data"], &event, &display, &page_url, &html)?))
        }
        Kind::News(slug) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let ids = find_all(&html, r#"class="invintus-player"[^>]*\bdata-eventid="(\d+)""#);
            if ids.is_empty() {
                return Err(ExtractError::unavailable("TVW: no video in this article"));
            }
            Ok(Extracted::Playlist(Playlist {
                id: slug.clone(),
                title: title_of(&html).unwrap_or(slug),
                extractor: "tvw:news".into(),
                webpage_url: page_url,
                entries: ids.into_iter().map(|id| Entry { url: format!("https://tvw.org/watch?eventID={id}"), id: Some(id), ..Default::default() }).collect(),
                ..Default::default()
            }))
        }
        Kind::Channel(name) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let hls = channel_stream(&html).ok_or_else(|| ExtractError::unavailable("TVW: no live stream on this page"))?;
            Ok(Extracted::Video(Media {
                title: title_of(&html).unwrap_or_else(|| name.clone()),
                id: name,
                extractor: "tvw:tvchannels".into(),
                webpage_url: page_url,
                is_live: Some(true),
                formats: vec![Format::hls("hls", &hls)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://tvw.org/video/billy-frank-jr-statue-maquette-unveiling-ceremony-2024011211/"), Some(Kind::Video("billy-frank-jr-statue-maquette-unveiling-ceremony-2024011211".into())));
        assert_eq!(kind("https://tvw.org/watch?eventID=2025041235"), Some(Kind::Video("2025041235".into())));
        assert_eq!(kind("https://tvw.org/2024/01/the-impact-issues-to-watch-in-the-2024-legislative-session/"), Some(Kind::News("the-impact-issues-to-watch-in-the-2024-legislative-session".into())));
        assert_eq!(kind("https://tvw.org/tvchannels/air/"), Some(Kind::Channel("air".into())));
        assert!(!matches("https://tvw.org/about/"));
    }

    #[test]
    fn parse() {
        let html = r#"<iframe id="invintus-persistent-stream-frame" src="https://player.invintus.com/index.html?clientID=9375922947&#038;encoder=%7B%22live247URI%22%3A%22https%3A%2F%2Fapi.v3.invintus.com%2FStreamURI%2Fpersis%2F9375922947%2FTVWAIR%2Fmedia.m3u8%22%7D" width="100%">"#;
        assert_eq!(channel_stream(html).as_deref(), Some("https://api.v3.invintus.com/StreamURI/persis/9375922947/TVWAIR/media.m3u8"));
        let d: Value = serde_json::from_str(r#"{"title":"Legislative Review","description":"<p>In</p>","startDateTime":"2025-04-18 20:00:00","streamingURIs":{"main":"https://a/m.m3u8","backup":"https://a/m.m3u8"},"captionPath":"https://c/x.vtt","eventStatus":"vod"}"#).unwrap();
        let m = event_media(&d, "2025041235", "x", "u", "").unwrap();
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.description.as_deref(), Some("In"));
        assert_eq!(m.upload_date.as_deref(), Some("20250418"));
    }
}
