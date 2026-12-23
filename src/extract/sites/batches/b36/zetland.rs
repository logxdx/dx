//! Zetland stories (`zetland.dk/<section>/<story>-<author>-<suffix>`): the read-aloud audio of an article. The story
//! data sits in the page's Next.js data: `__NEXT_DATA__` on the old pages, the React server-component payload
//! (`self.__next_f.push([1, "..."])`) on the current ones. Its `audioFiles` list the MP3 and Opus renditions; the
//! sharer, dates and title come from the same data, with the page's meta tags as fallback.

use super::common::{audio_codec, next_data, re};
use crate::extract::util::{date_from_unix, json_after, json_ld, jstr, meta, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn parse_url(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://www\.zetland\.dk/\w+/((\w{8})-(\w{8})-\w{5})").captures(url)?;
    Some((c[1].to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

/// The text of the page's React server-component payload (its string chunks, JSON-decoded and joined).
fn flight_text(html: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"self\.__next_f\.push\(\[1,"((?:[^"\\]|\\.)*)"\]\)"#)
        .captures_iter(html)
        .filter_map(|c| serde_json::from_str::<String>(&format!("\"{}\"", &c[1])).ok())
        .collect()
}

fn str_field(text: &str, key: &str) -> Option<String> {
    let r = regex::Regex::new(&format!(r#""{key}":("(?:[^"\\]|\\.)*")"#)).ok()?;
    serde_json::from_str::<String>(&r.captures(text)?[1]).ok().filter(|s| !s.trim().is_empty())
}

/// The story object (or the parts of it found in a server-component payload).
fn story(html: &str, id: Option<&str>) -> Value {
    if let Some(s) = next_data(html).and_then(|d| d.pointer("/props/pageProps/initialState/consume/story/story").cloned()) {
        return s;
    }
    let t = flight_text(html);
    let mut s = serde_json::json!({});
    s["story_content"]["meta"]["audioFiles"] = json_after(&t, "\"audioFiles\":").unwrap_or(Value::Null);
    s["sharer"] = json_after(&t, "\"sharer\":").unwrap_or(Value::Null);
    for k in ["published_at", "revised_at"] {
        if let Some(v) = str_field(&t, k) {
            s[k] = Value::String(v);
        }
    }
    // The story's own title follows its canonical link: `"url":"https://www.zetland.dk/historie/<id>","title":"..."`.
    if let Some(id) = id {
        let r = regex::Regex::new(&format!(r#""url":"https://www\.zetland\.dk/\w+/{}","title":("(?:[^"\\]|\\.)*")"#, regex::escape(id)));
        if let Some(t) = r.ok().and_then(|r| r.captures(&t).and_then(|c| serde_json::from_str::<String>(&c[1]).ok())) {
            s["title"] = Value::String(t);
        }
    }
    s
}

fn formats(story: &Value) -> Vec<Format> {
    story["story_content"]["meta"]["audioFiles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().filter(|u| u.starts_with("http")))
        .map(|u| {
            let ext = url_ext(u).unwrap_or_else(|| "mp3".into());
            let mut f = Format::http(&ext, u, &ext);
            f.vcodec = Some("none".into());
            // Apple's CAF container (Opus inside, for Safari); prefer the MP3 and Opus files.
            f.acodec = Some(if ext == "caf" { "opus" } else { audio_codec(&ext).unwrap_or(&ext) }.into());
            f.abr = super::common::search(u, &[r"\.(\d{2,3})k\.\w+$"]).and_then(|b| b.parse().ok());
            if ext == "caf" {
                f.preference = Some(-5);
            }
            f
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, author_id) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let s = story(&html, Some(&id));
    let mut formats = formats(&s);
    super::common::unique_ids(&mut formats);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Zetland: this story has no audio"));
    }
    let ld = json_ld(&html).into_iter().find(|v| v["headline"].is_string() || v["datePublished"].is_string()).unwrap_or_default();
    let ts = jstr(&s, &["published_at"])
        .or_else(|| meta(&html, &["article:published_time"]))
        .or_else(|| jstr(&ld, &["datePublished"]))
        .and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        title: jstr(&s, &["story_content", "content", "title"])
            .or_else(|| jstr(&s, &["title"]))
            .or_else(|| meta(&html, &["title", "og:title", "twitter:title"]))
            .unwrap_or_else(|| id.clone()),
        id,
        extractor: "ZetlandDKArticle".into(),
        webpage_url: page,
        uploader: jstr(&s, &["sharer", "name"]).or_else(|| meta(&html, &["author"])).or_else(|| jstr(&ld, &["author", "name"])),
        uploader_id: jstr(&s, &["sharer", "sharer_id"]).or(Some(author_id)),
        description: jstr(&s, &["story_content", "content", "socialDescription"])
            .or_else(|| meta(&html, &["description", "og:description", "twitter:description"])),
        thumbnail: meta(&html, &["og:image", "twitter:image"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_payload() {
        assert_eq!(
            parse_url("https://www.zetland.dk/historie/sO9aq2MY-a81VP3BY-66e69?utm_source=instagram"),
            Some(("sO9aq2MY-a81VP3BY-66e69".into(), "a81VP3BY".into()))
        );
        assert!(!matches("https://www.zetland.dk/"));
        let payload = r#"{\"meta\":{\"audioFiles\":[\"https://storage.googleapis.com/z/a.mp3\",\"https://media.zetland.dk/p/a.v1.2.96k.opus\"]},\"sharer\":{\"sharer_id\":\"a81VP3BY\",\"name\":\"Helle Fuusager\"},\"published_at\":\"2024-01-16T04:59:52.254+01:00\""#;
        let html = format!(r#"<script>self.__next_f.push([1,"{payload}"])</script>"#);
        let s = story(&html, None);
        let f = formats(&s);
        assert_eq!(f.len(), 2);
        assert_eq!((f[1].acodec.as_deref(), f[1].abr), (Some("opus"), Some(96.0)));
        assert_eq!(jstr(&s, &["sharer", "name"]).as_deref(), Some("Helle Fuusager"));
        assert_eq!(jstr(&s, &["published_at"]).and_then(|d| unix_from_iso(&d)), Some(1705377592));
    }
}
