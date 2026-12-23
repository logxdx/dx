//! DR Bonanza (`dr.dk/bonanza/<kind>/<n>/<show>/<id>/<slug>`), DR's old archive: the page's HTML5 `<source>`s and
//! its `currentAsset` data. DR closed Bonanza in favour of DR TV's "Gensyn" archive; its links now lead to a notice,
//! answered as VIDEO_UNAVAILABLE.

use super::common::search;
use crate::extract::util::{html_unescape, host, json_after, jstr, parse_duration, path_parts, url_ext, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

fn ids(url: &str) -> Option<(String, String)> {
    if host(url) != "dr.dk" {
        return None;
    }
    let p = path_parts(url);
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["bonanza", _, n, _, id, slug, ..] if n.chars().all(|c| c.is_ascii_digit()) && id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() => {
            Some((id.to_string(), slug.to_string()))
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn formats_from(html: &str, page: &str) -> Vec<Format> {
    let mut out = Vec::new();
    for c in Regex::new(r#"<source[^>]+src=["']([^"']+)["']"#).unwrap().captures_iter(html) {
        let u = url_join(page, &html_unescape(&c[1]));
        if out.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        match url_ext(&u).as_deref() {
            Some("m3u8") => out.push(Format::hls("hls", &u)),
            Some(e @ ("mp4" | "mp3" | "m4a")) => {
                let f = Format::http(e, &u, e);
                out.push(if e == "mp4" { f } else { f.audio_only(e) });
            }
            _ => {}
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, display_id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if !final_url.contains("/bonanza/") {
        return Err(ExtractError::unavailable("DR Bonanza has closed; its programmes moved to DR TV (dr.dk/drtv), search for them there"));
    }
    let formats = formats_from(&html, &final_url);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("DR Bonanza: no video on this page"));
    }
    let asset = json_after(&html, "currentAsset =").unwrap_or_default();
    let field = |name: &str| search(&html, &[&format!(r"<div[^>]+>\s*<p>{name}:<p>\s*</div>\s*<div[^>]+>\s*<p>([^<]+)</p>")]);
    Ok(Extracted::Video(Media {
        id: jstr(&asset, &["AssetId"]).unwrap_or(id),
        title: jstr(&asset, &["AssetTitle"]).map(|t| html_unescape(&t).trim().to_string()).unwrap_or(display_id),
        extractor: "DRBonanza".into(),
        webpage_url: url.to_string(),
        description: field("Programinfo"),
        duration: field("Tid").and_then(|d| parse_duration(&d)),
        thumbnail: jstr(&asset, &["AssetImageUrl"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_sources() {
        assert_eq!(
            ids("http://www.dr.dk/bonanza/serie/154/matador/40312/matador---0824-komme-fremmede-"),
            Some(("40312".into(), "matador---0824-komme-fremmede-".into()))
        );
        assert!(ids("https://www.dr.dk/bonanza/").is_none());
        let f = formats_from(r#"<video><source src="https://x/a.m3u8" type="application/x-mpegURL"><source src="/b.mp4"></video>"#, "https://www.dr.dk/bonanza/x");
        assert_eq!(f.iter().map(|f| f.url.as_str()).collect::<Vec<_>>(), vec!["https://x/a.m3u8", "https://www.dr.dk/b.mp4"]);
    }
}
