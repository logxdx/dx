//! mx3 (`mx3.ch/t/<id>`, `neo.mx3.ch/t/<id>`, `volksmusik.mx3.ch/t/<id>`): Swiss music platform. Metadata from the
//! track's `.json`; the formats are the player asset (default and `hd`), the download and the source file, each kept
//! when it answers (they redirect to signed storage links, so the track link itself is the format URL).

use super::common::{audio_codec, element_by_class, re};
use crate::extract::util::{html_unescape, jstr, mime_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

/// (domain, track id).
fn parts(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?((?:neo\.|volksmusik\.)?mx3\.ch)/t/(\w+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

const FORMATS: &[(&str, &str, i32)] = &[("player_asset", "default", 0), ("player_asset?quality=hd", "hd", 1), ("download", "download", 2), ("player_asset?quality=source", "source", 2)];

/// The `<dt>name</dt><dd>value</dd>` of the page's "more info" block.
fn info_field(more: &str, name: &str) -> Option<String> {
    let r = regex::Regex::new(&format!(r"(?s)<dt[^>]*>\s*{}\s*</dt>\s*<dd[^>]*>(.*?)</dd>", regex::escape(name))).ok()?;
    let v = html_unescape(r.captures(more)?[1].trim());
    (!v.is_empty()).then_some(v)
}

fn media_from(data: &Value, html: &str, id: &str, url: &str) -> Media {
    let more = element_by_class(html, "single-more-info").unwrap_or_default();
    let tags = info_field(&more, "Tag").map(|t| t.split(", ").map(str::to_string).collect()).unwrap_or_default();
    Media {
        id: id.to_string(),
        title: jstr(data, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Mx3".into(),
        webpage_url: url.to_string(),
        uploader: jstr(data, &["performer_name"]).or_else(|| jstr(data, &["artist"])),
        description: info_field(&more, "Description"),
        thumbnail: jstr(data, &["picture_url_xlarge"]).or_else(|| jstr(data, &["picture_url"])),
        tags,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (domain, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let data = http.get_json(&format!("https://{domain}/t/{id}.json"), &[]).await.unwrap_or(Value::Null);
    let mut media = media_from(&data, &html, &id, url);
    if domain.starts_with("neo.") {
        media.extractor = "Mx3Neo".into();
    } else if domain.starts_with("volksmusik.") {
        media.extractor = "Mx3Volksmusik".into();
    }
    let video = jstr(&data, &["type"]).as_deref() == Some("video");
    for (path, fid, pref) in FORMATS {
        let u = format!("https://{domain}/tracks/{id}/{path}");
        let Ok((_, ct, size)) = http.probe(&u, &[]).await else { continue };
        let ext = ct.as_deref().and_then(mime_ext).map(str::to_string).unwrap_or_else(|| if video { "mp4".into() } else { "mp3".into() });
        let mut f = Format::http(fid, &u, &ext);
        if !video && !matches!(ext.as_str(), "mp4" | "mov" | "webm") {
            f = f.audio_only(audio_codec(&ext));
        }
        f.filesize = size.filter(|n| *n > 0);
        f.preference = Some(*pref);
        media.formats.push(f);
    }
    if media.formats.is_empty() {
        return Err(ExtractError::unavailable("mx3: this track has no playable file"));
    }
    Ok(Extracted::Video(media))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_page() {
        assert_eq!(parts("https://mx3.ch/t/1Cru"), Some(("mx3.ch".into(), "1Cru".into())));
        assert_eq!(parts("https://neo.mx3.ch/t/1hpd"), Some(("neo.mx3.ch".into(), "1hpd".into())));
        assert_eq!(parts("https://volksmusik.mx3.ch/t/Zx"), Some(("volksmusik.mx3.ch".into(), "Zx".into())));
        assert!(!matches("https://mx3.ch/tortuetortue"));
        let html = r#"<div class="single-more-info"><dl><dt>Description</dt><dd>Un titre</dd><dt> Tag </dt><dd>pop, rock</dd></dl></div>"#;
        let m = media_from(&json!({"title": "S'envoler", "artist": "Tortue Tortue"}), html, "1Cru", "u");
        assert_eq!(m.title, "S'envoler");
        assert_eq!(m.uploader.as_deref(), Some("Tortue Tortue"));
        assert_eq!(m.description.as_deref(), Some("Un titre"));
        assert_eq!(m.tags, vec!["pop".to_string(), "rock".to_string()]);
    }
}
