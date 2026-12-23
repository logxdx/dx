//! WWE videos (`wwe.com/videos/<slug>`, and the national sites such as `de.wwe.com`): the page's Drupal settings
//! hold the video landing's first playlist item, with its HLS manifest and caption tracks.

use super::common::{page, re};
use crate::extract::util::{json_after, jstr, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn display_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:[^/]+\.)?wwe\.com/(?:[^/?#]+/)*videos/([^/?#&]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The Drupal settings: the `drupal-settings-json` script of Drupal 8+, or the `Drupal.settings` of older pages.
fn drupal_settings(html: &str) -> Option<Value> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&RE, r#"(?s)<script[^>]+data-drupal-selector=["']drupal-settings-json["'][^>]*>(.*?)</script>"#).captures(html) {
        if let Ok(v) = serde_json::from_str(c[1].trim()) {
            return Some(v);
        }
    }
    let i = html.find("Drupal.settings")?;
    json_after(&html[i..], "Drupal.settings,")
}

fn media(item: &Value, id: &str, url: &str) -> Result<Media> {
    let file = jstr(item, &["file"]).ok_or_else(|| ExtractError::unavailable("WWE: no stream for this video"))?;
    let file = if file.starts_with("//") { format!("https:{file}") } else { file };
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in item["tracks"].as_array().into_iter().flatten() {
        if t["kind"] != "captions" {
            continue;
        }
        let Some(u) = jstr(t, &["file"]).filter(|u| u.starts_with("http")) else { continue };
        let label = jstr(t, &["label"]);
        let lang = match label.as_deref() {
            Some("English") | None => "en".to_string(),
            Some("Deutsch") => "de".to_string(),
            Some(l) => l.to_string(),
        };
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext, name: label });
    }
    Ok(Media {
        id: id.to_string(),
        title: jstr(item, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "WWE".into(),
        webpage_url: url.into(),
        description: jstr(item, &["description"]).filter(|d| !d.is_empty()),
        thumbnail: jstr(item, &["image"]).map(|i| url_join(url, &i)),
        channel: jstr(item, &["show_name"]).filter(|s| !s.is_empty()),
        formats: vec![Format::hls("hls", &file)],
        subtitles,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = page(http, url, "WWE").await?;
    let settings = drupal_settings(&html).ok_or_else(|| ExtractError::parse("WWE: no page settings"))?;
    let landing = &settings["WWEVideoLanding"];
    let item = landing["initialVideo"]["playlist"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("WWE: no video on this page"))?;
    let id = jstr(landing, &["initialVideoId"]).or_else(|| jstr(item, &["nid"])).unwrap_or_default();
    Ok(Extracted::Video(media(item, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert_eq!(display_id("https://www.wwe.com/videos/daniel-bryan-vs-andrade-cien-almas-smackdown-live-sept-4-2018").as_deref(), Some("daniel-bryan-vs-andrade-cien-almas-smackdown-live-sept-4-2018"));
        assert!(matches("https://de.wwe.com/videos/gran-metalik-vs-tony-nese-wwe-205-live-sept-4-2018"));
        assert!(!matches("https://www.wwe.com/shows/raw/2018-11-12"));
        let html = r#"<script type="application/json" data-drupal-selector="drupal-settings-json">{"WWEVideoLanding":{"initialVideoId":"40048199","initialVideo":{"playlist":[{"file":"//vod.wwe.com/a.m3u8","title":"T","image":"/f/a.jpg","tracks":[{"label":"English","file":"https://cdn5.wwe.com/a_cc_en.vtt","kind":"captions"}]}]}}}</script>"#;
        let s = drupal_settings(html).unwrap();
        let m = media(&s["WWEVideoLanding"]["initialVideo"]["playlist"][0], "40048199", "https://www.wwe.com/videos/x").unwrap();
        assert_eq!(m.formats[0].url, "https://vod.wwe.com/a.m3u8");
        assert_eq!(m.thumbnail.as_deref(), Some("https://www.wwe.com/f/a.jpg"));
        assert_eq!(m.subtitles["en"][0].ext, "vtt");
        let old = r#"jQuery.extend(Drupal.settings, {"WWEVideoLanding":{"initialVideoId":"1"}});"#;
        assert_eq!(drupal_settings(old).unwrap()["WWEVideoLanding"]["initialVideoId"], "1");
    }
}
