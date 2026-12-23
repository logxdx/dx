//! Noice, the Indonesian podcast app (`open.noice.id/content/<uuid>`): an episode's audio (its raw file and/or HLS)
//! and metadata from the page's Next.js data. The site's WAF answers some networks with a block page (status 567),
//! which is answered with BLOCKED.

use super::common::{cap, next_data};
use crate::extract::util::{date_from_unix, jnum, jstr, meta, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn content_id(url: &str) -> Option<String> {
    cap(r"^https?://open\.noice\.id/content/([a-fA-F0-9-]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    content_id(url).is_some()
}

fn clean(s: &str) -> String {
    let t = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(s, " ").into_owned()).unwrap_or_default();
    crate::extract::util::html_unescape(t.split_whitespace().collect::<Vec<_>>().join(" ").trim())
}

fn media_from(d: &Value, html: &str, id: &str, url: &str) -> Media {
    let mut formats = Vec::new();
    for k in ["rawContentUrl", "url"] {
        let Some(u) = jstr(d, &[k]).filter(|u| u.starts_with("http")) else { continue };
        if formats.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        if url_ext(&u).as_deref() == Some("m3u8") {
            formats.push(Format::hls("hls", &u));
        } else {
            formats.push(Format::http("mp3", &u, "mp3").audio_only("mp3"));
        }
    }
    let ts = jstr(d, &["publishedAt"]).or_else(|| jstr(d, &["createdAt"])).and_then(|t| unix_from_iso(&t));
    Media {
        id: jstr(d, &["id"]).unwrap_or_else(|| id.to_string()),
        title: jstr(d, &["title"]).or_else(|| meta(html, &["og:title"])).unwrap_or_else(|| id.to_string()),
        extractor: "NoicePodcast".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["description"]).or_else(|| jstr(d, &["htmlDescription"]).map(|h| clean(&h))).or_else(|| meta(html, &["description", "og:description"])),
        thumbnail: jstr(d, &["image"]).or_else(|| meta(html, &["og:image"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(d, &["duration"]),
        channel: jstr(d, &["catalog", "title"]),
        channel_id: jstr(d, &["catalog", "id"]).or_else(|| jstr(d, &["catalogId"])),
        like_count: jnum(d, &["meta", "aggregations", "likes"]).map(|n| n as u64),
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = content_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| if e.message.contains(" 567") { ExtractError::blocked("open.noice.id") } else { e })?;
    let data = next_data(&html).ok_or_else(|| ExtractError::parse("Noice: no page data"))?;
    let d = &data["props"]["pageProps"]["contentDetails"];
    if !d.is_object() {
        return Err(ExtractError::unavailable("Noice: no such episode"));
    }
    let m = media_from(d, &html, &id, url);
    if m.formats.is_empty() {
        return Err(ExtractError::login("Noice: this episode is for subscribers (pass --cookies from a signed-in browser session)"));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(content_id("https://open.noice.id/content/7694bb04-ff0f-40fa-a60b-5b39f29584b2").as_deref(), Some("7694bb04-ff0f-40fa-a60b-5b39f29584b2"));
        assert!(!matches("https://open.noice.id/catalog/7694bb04"));
    }

    #[test]
    fn details() {
        let d = json!({"id": "x", "title": "T", "rawContentUrl": "https://c/a.mp3", "url": "https://c/a.m3u8", "htmlDescription": "<p>a &amp; b</p>",
            "publishedAt": "2023-01-26T04:00:00.000Z", "duration": 3600, "catalog": {"id": "c1", "title": "Cat"}});
        let m = media_from(&d, "", "x", "u");
        assert_eq!(m.formats.len(), 2);
        assert!(m.formats[0].is_audio_only());
        assert_eq!(m.description.as_deref(), Some("a & b"));
        assert_eq!(m.channel.as_deref(), Some("Cat"));
    }
}
