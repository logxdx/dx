//! Library of Congress (`loc.gov/item/<id>`, `loc.gov/today/cyberlc/feature_wdesc.php?rec=<id>`): the item's media
//! player, through `media.loc.gov`'s media service (HLS and the file), plus the page's download links.

use super::common::search;
use crate::extract::util::{host, html_unescape, jnum, jstr, ju64, meta, path_parts, query_param, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    item_id(url).is_some()
}

fn item_id(url: &str) -> Option<String> {
    if host(url) != "loc.gov" {
        return None;
    }
    let p = path_parts(url);
    let id = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["item", id, ..] => id.to_string(),
        ["today", "cyberlc", "feature_wdesc.php"] => query_param(url, "rec")?,
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')).then_some(id)
}

fn media_id(html: &str) -> Option<String> {
    search(
        html,
        &[
            r#"id=["']media-player-([^"']+)["']"#,
            r#"<video[^>]+id=["']uuid-([^"']+)["']"#,
            r#"<video[^>]+data-uuid=["']([^"']+)["']"#,
            r#"mediaObjectId\s*:\s*["']([^"']+)["']"#,
            r#"data-tab="share-media-([0-9A-F]{32})""#,
        ],
    )
}

/// `12.3 MB` as bytes.
fn parse_size(s: &str) -> Option<u64> {
    let s = html_unescape(s).replace('\u{a0}', " ");
    let mut it = s.split_whitespace();
    let n: f64 = it.next()?.replace(',', "").parse().ok()?;
    let mul = match it.next().unwrap_or("B").to_ascii_uppercase().as_str() {
        "B" | "BYTES" => 1.0,
        "KB" | "K" => 1e3,
        "MB" | "M" => 1e6,
        "GB" | "G" => 1e9,
        "KIB" => 1024.0,
        "MIB" => 1048576.0,
        "GIB" => 1073741824.0,
        _ => return None,
    };
    Some((n * mul) as u64)
}

/// The page's `<option value="<url>" data-file-download=...>MP4 (12 MB)</option>` download links.
fn download_formats(html: &str) -> Vec<Format> {
    let re = Regex::new(r#"<option[^>]+value=["']([^"']+)["'][^>]+data-file-download=[^>]+>\s*([^<(]+?)(?:(?:&nbsp;|\s+)\(([^)<]+)\))?\s*<"#).unwrap();
    let mut out: Vec<Format> = Vec::new();
    for c in re.captures_iter(html) {
        let id = c[2].trim().to_ascii_lowercase();
        if matches!(id.as_str(), "gif" | "jpeg") {
            continue;
        }
        let u = html_unescape(&c[1]);
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
        let mut f = Format::http(&id.replace(' ', "-"), &u, &ext);
        f.filesize_approx = c.get(3).and_then(|s| parse_size(s.as_str()));
        out.push(f);
    }
    out
}

/// HLS and file formats from the media service's derivative link (`rtmp://.../vod/mp4:path` in older records).
fn stream_formats(media_url: &str, is_video: bool) -> Vec<Format> {
    let mut u = media_url.replace("rtmp", "https");
    if !matches!(url_ext(&u).as_deref(), Some("mp4" | "mp3")) {
        u.push_str(if is_video { ".mp4" } else { ".mp3" });
    }
    let mut out = Vec::new();
    if u.contains("/vod/mp4:") {
        out.push(Format::hls("hls", &format!("{}.m3u8", u.replace("/vod/mp4:", "/hls-vod/media/"))));
    }
    let re = Regex::new(r"(://[^/]+/)(?:[^/]+/)*(?:mp4|mp3):").unwrap();
    let file = re.replace(&u, "$1").into_owned();
    let ext = url_ext(&file).unwrap_or_else(|| "mp4".into());
    let f = Format::http("http", &file, &ext);
    out.push(if is_video { f } else { f.audio_only("mp3") });
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = item_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page, html) = http.get_text(url, &[]).await?;
    let mid = media_id(&html).ok_or_else(|| ExtractError::unavailable("Library of Congress: no audio or video on this page"))?;
    let data = http.get_json(&format!("https://media.loc.gov/services/v1/media?id={mid}&context=json"), &[]).await?;
    let mo = &data["mediaObject"];
    let der = &mo["derivatives"][0];
    let media_url = jstr(der, &["derivativeUrl"]).ok_or_else(|| ExtractError::unavailable("Library of Congress: media not found"))?;
    let is_video = jstr(mo, &["mediaType"]).unwrap_or_else(|| "v".into()).eq_ignore_ascii_case("v");
    let mut formats = stream_formats(&media_url, is_video);
    formats.extend(download_formats(&html));
    let mut subtitles = BTreeMap::new();
    if let Some(cc) = jstr(mo, &["ccUrl"]) {
        subtitles.insert("en".to_string(), vec![Subtitle { url: cc, ext: "ttml".into(), name: None }]);
    }
    let title = jstr(der, &["shortName"]).or_else(|| jstr(mo, &["shortName"])).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "loc".into(),
        webpage_url: page,
        thumbnail: meta(&html, &["og:image"]),
        duration: jnum(mo, &["duration"]).filter(|d| *d > 0.0),
        view_count: ju64(mo, &["viewCount"]),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_ids_and_formats() {
        assert_eq!(item_id("http://loc.gov/item/90716351/").as_deref(), Some("90716351"));
        assert_eq!(item_id("https://www.loc.gov/today/cyberlc/feature_wdesc.php?rec=5578").as_deref(), Some("5578"));
        assert_eq!(item_id("https://www.loc.gov/item/ihas.200197114/").as_deref(), Some("ihas.200197114"));
        assert_eq!(item_id("https://www.loc.gov/item/afc1981005_afs20503/").as_deref(), Some("afc1981005_afs20503"));
        assert!(item_id("https://www.loc.gov/search/?q=x").is_none());
        assert_eq!(media_id(r#"<div id="media-player-1A2B" class="media-player">"#).as_deref(), Some("1A2B"));
        assert_eq!(media_id("mediaObjectId: '5578ABC'").as_deref(), Some("5578ABC"));
        let f = stream_formats("rtmp://stream.media.loc.gov/vod/mp4:mbrs/ntscrm/00068306/00068306", true);
        assert_eq!(f[0].url, "https://stream.media.loc.gov/hls-vod/media/mbrs/ntscrm/00068306/00068306.mp4.m3u8");
        assert_eq!(f[1].url, "https://stream.media.loc.gov/mbrs/ntscrm/00068306/00068306.mp4");
        let h = r#"<option value="https://tile.loc.gov/a.mp4" data-file-download="MP4">MP4&nbsp;(268.8 MB)</option><option value="https://tile.loc.gov/a.gif" data-file-download="GIF">GIF</option>"#;
        let d = download_formats(h);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].format_id.as_str(), d[0].filesize_approx), ("mp4", Some(268_800_000)));
    }
}
