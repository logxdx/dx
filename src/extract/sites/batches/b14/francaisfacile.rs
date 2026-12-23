//! RFI Français facile (`francaisfacile.rfi.fr/<lang>/actualité/<slug>` and `.../podcasts/<show>/<slug>`): the page's
//! `<script data-media-id type="application/json">` player data names the MP3, with JSON-LD for the dates.

use crate::extract::util::{host, html_title, jstr, json_ld, meta, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn display_id(url: &str) -> Option<String> {
    if host(url) != "francaisfacile.rfi.fr" {
        return None;
    }
    let p = path_parts(url);
    let s: Vec<&str> = p.iter().map(String::as_str).collect();
    let id = match s.as_slice() {
        [lang, section, id] if lang.len() == 2 && (*section == "actualit%C3%A9" || *section == "actualité" || section.eq_ignore_ascii_case("actualit%c3%a9")) => *id,
        [lang, "podcasts", _, id] if lang.len() == 2 => *id,
        _ => return None,
    };
    let decoded = url::form_urlencoded::parse(format!("x={}", id.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned())?;
    (!decoded.is_empty()).then_some(decoded)
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

/// The first `<script data-media-id ... type="application/json">` object.
fn player_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<script[^>]+\bdata-media-id=[^>]+\btype="application/json"[^>]*>"#).unwrap());
    let m = re.find(html)?;
    crate::extract::util::json_at(html, m.end())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(url, &[]).await?;
    let data = player_data(&html).ok_or_else(|| ExtractError::unavailable("Français facile: no audio on this page"))?;
    let src = data["sources"].as_array().into_iter().flatten().find_map(|s| jstr(s, &["url"]).filter(|u| u.starts_with("http")));
    let src = src.ok_or_else(|| ExtractError::unavailable("Français facile: no audio file"))?;
    let duration = data["sources"].as_array().into_iter().flatten().find_map(|s| s["duration"].as_f64());
    let ext = crate::extract::util::url_ext(&src).unwrap_or_else(|| "mp3".into());
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["datePublished"]).is_some() || jstr(v, &["@type"]).is_some_and(|t| t.contains("Article"))).unwrap_or(Value::Null);
    let ts = jstr(&ld, &["datePublished"]).and_then(|d| unix_from_iso(&d));
    let thumb = jstr(&ld, &["image", "url"]).or_else(|| jstr(&ld, &["thumbnailUrl"])).or_else(|| meta(&html, &["og:image"]));
    let id = jstr(&data, &["mediaId"]).unwrap_or_else(|| display.clone());
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&data, &["title"]).or_else(|| jstr(&ld, &["headline"])).or_else(|| html_title(&html)).unwrap_or(display),
        extractor: "FrancaisFacile".into(),
        webpage_url: page_url,
        description: jstr(&ld, &["description"]).or_else(|| meta(&html, &["og:description", "description"])),
        duration,
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        formats: vec![Format::http("http", &src, &ext).audio_only(&ext)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert_eq!(
            display_id("https://francaisfacile.rfi.fr/fr/actualit%C3%A9/20250305-r%C3%A9concilier-les-jeunes-avec-la-lecture-gr%C3%A2ce-aux-r%C3%A9seaux-sociaux").as_deref(),
            Some("20250305-réconcilier-les-jeunes-avec-la-lecture-grâce-aux-réseaux-sociaux")
        );
        assert_eq!(
            display_id("https://francaisfacile.rfi.fr/fr/podcasts/un-mot-une-histoire/20250317-le-mot-de-david-foenkinos-peut-%C3%AAtre").as_deref(),
            Some("20250317-le-mot-de-david-foenkinos-peut-être")
        );
        assert_eq!(display_id("https://francaisfacile.rfi.fr/fr/podcasts/un-mot-une-histoire"), None);
        let html = r#"<script data-media-id="WBMZ59441-FLE-FR-20250317" type="application/json">
            {"mediaId":"WBMZ59441-FLE-FR-20250317","sources":[{"url":"https:\/\/aod-fle.akamaized.net\/a.mp3","duration":198.96}]}</script>"#;
        let d = player_data(html).unwrap();
        assert_eq!(jstr(&d, &["sources", "0", "url"]).as_deref(), Some("https://aod-fle.akamaized.net/a.mp3"));
    }
}
