//! SampleFocus (`samplefocus.com/samples/<slug>`): a sound sample's MP3 preview, with its uploader, tags and counts,
//! from the page's player data (the `SampleHero` component's props) or its JSON-LD `AudioObject`.

use super::common::re;
use crate::extract::util::{date_from_unix, html_unescape, jnum, json_at, json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?samplefocus\.com/samples/([^/?&#]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The `{"sample":{...}}` props object of the page (HTML-escaped inside a script or attribute, or plain).
fn sample_props(html: &str) -> Option<Value> {
    for text in [html.to_string(), html_unescape(html)] {
        if let Some(i) = text.find(r#"{"sample":{"id":"#) {
            if let Some(v) = json_at(&text, i) {
                return Some(v["sample"].clone());
            }
        }
    }
    None
}

fn parse(html: &str, slug: &str, url: &str) -> Result<Media> {
    let s = sample_props(html).unwrap_or(Value::Null);
    let ld = json_ld(html).into_iter().find(|v| v["@type"].as_str() == Some("AudioObject")).unwrap_or(Value::Null);
    let mp3 = jstr(&s, &["sample_mp3_url"])
        .or_else(|| jstr(&ld, &["contentUrl"]))
        .ok_or_else(|| ExtractError::unavailable("SampleFocus: this sample has no audio"))?;
    let id = jstr(&s, &["id"]).or_else(|| crate::extract::util::path_parts(&mp3).get(2).cloned()).unwrap_or_else(|| slug.to_string());
    let title = jstr(&s, &["name"])
        .or_else(|| jstr(&ld, &["name"]))
        .or_else(|| meta(html, &["og:title"]))
        .map(|t| html_unescape(&t))
        .unwrap_or_else(|| slug.to_string());
    let ts = jstr(&s, &["published_at"]).or_else(|| jstr(&ld, &["uploadDate"])).and_then(|t| unix_from_iso(&t));
    let mut f = Format::http("mp3", &mp3, "mp3").audio_only("mp3").header("Referer", url);
    f.format_note = Some("preview".into());
    Ok(Media {
        id,
        title,
        extractor: "SampleFocus".into(),
        webpage_url: url.to_string(),
        description: jstr(&ld, &["description"]),
        uploader: jstr(&s, &["user_display_name_truncated"]).or_else(|| jstr(&ld, &["creator", "name"])),
        uploader_id: jstr(&s, &["user_slug"]),
        duration: jnum(&s, &["duration"]).or_else(|| jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d))),
        like_count: jnum(&s, &["favorites_count"]).map(|n| n as u64),
        view_count: jnum(&s, &["plays_count"]).map(|n| n as u64),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(&s, &["sample_waveform_url"]).or_else(|| meta(html, &["og:image"])),
        tags: s["tag_list"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("SampleFocus: no such sample"),
        _ => e,
    })?;
    Ok(Extracted::Video(parse(&html, &slug, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(slug("https://samplefocus.com/samples/lil-peep-sad-emo-guitar").as_deref(), Some("lil-peep-sad-emo-guitar"));
        assert!(slug("https://samplefocus.com/categories/guitar").is_none());
        let h = r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"AudioObject","name":"Lil Peep Sad Emo Guitar","contentUrl":"https://c/samples/sample_files/40316/d3/mp3/_girls124.mp3?1","duration":"PT31.0S","creator":{"@type":"Person","name":"CapsCtrl"}}</script>
<script type="application/json" data-component-name="SampleHero">{"sample":{"id":40316,"name":"Lil Peep Sad Emo Guitar","sample_mp3_url":"https://c/samples/sample_files/40316/d3/mp3/_girls124.mp3?1","user_slug":"capsctrl","user_display_name_truncated":"CapsCtrl","favorites_count":777,"duration":"30.97","tag_list":["emo","guitar"]},"currentUser":null}</script>"#;
        let m = parse(h, "lil-peep-sad-emo-guitar", "https://samplefocus.com/samples/lil-peep-sad-emo-guitar").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str()), ("40316", "Lil Peep Sad Emo Guitar"));
        assert_eq!((m.uploader.as_deref(), m.uploader_id.as_deref(), m.like_count), (Some("CapsCtrl"), Some("capsctrl"), Some(777)));
        assert_eq!(m.duration, Some(30.97));
        assert_eq!(m.formats[0].http_headers.get("Referer").map(String::as_str), Some("https://samplefocus.com/samples/lil-peep-sad-emo-guitar"));
    }
}
