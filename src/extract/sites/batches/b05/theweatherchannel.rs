//! The Weather Channel (`weather.com/[<locale>/].../video/<slug>`): the video's variants from weather.com's CMS
//! (`redux-dal` API): HLS, MP4, thumbnails and captions. Older videos on ThePlatform (`link.theplatform.com`) are read
//! through its SMIL.

use crate::extract::util::{date_from_unix, html_unescape, jstr, parse_duration, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    asset(url).is_some()
}

/// (asset name — the link's path, locale prefix included, as the CMS knows it; locale).
fn asset(url: &str) -> Option<(String, Option<String>)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.host_str()?.to_ascii_lowercase().as_str(), "weather.com" | "www.weather.com") {
        return None;
    }
    let p = path_parts(url);
    let vi = p.iter().position(|s| s == "video")?;
    if vi + 2 != p.len() || p[vi + 1].is_empty() {
        return None;
    }
    let locale = p.first().filter(|l| {
        let b = l.as_bytes();
        b.len() == 5 && b[2] == b'-' && b[..2].iter().all(u8::is_ascii_lowercase) && b[3..].iter().all(u8::is_ascii_uppercase)
    });
    Some((format!("/{}", p.join("/")), locale.cloned()))
}

/// Files from a ThePlatform SMIL (`<video src="..." system-bitrate=".." height=".."/>`).
fn smil_formats(smil: &str) -> Vec<Format> {
    let tag = Regex::new(r"(?s)<video\s[^>]*>").unwrap();
    let attr = |t: &str, n: &str| Regex::new(&format!(r#"\b{n}="([^"]*)""#)).ok()?.captures(t).map(|c| html_unescape(&c[1]));
    let mut out = Vec::new();
    for m in tag.find_iter(smil) {
        let t = m.as_str();
        let Some(src) = attr(t, "src").filter(|s| s.starts_with("http")) else { continue };
        if url_ext(&src).as_deref() == Some("m3u8") {
            out.push(Format::hls("tp-hls", &src));
            continue;
        }
        let br = attr(t, "system-bitrate").and_then(|b| b.parse::<f64>().ok());
        let mut f = Format::http(&format!("tp-{}", br.map(|b| (b / 1000.0) as u64).unwrap_or(out.len() as u64)), &src, &url_ext(&src).unwrap_or_else(|| "mp4".into()));
        f.tbr = br.map(|b| b / 1000.0);
        f.height = attr(t, "height").and_then(|h| h.parse().ok());
        f.width = attr(t, "width").and_then(|w| w.parse().ok());
        out.push(f);
    }
    out
}

fn is_theplatform(u: &str) -> bool {
    url::Url::parse(u).ok().and_then(|u| u.host_str().map(|h| h == "link.theplatform.com" || h == "link.theplatform.eu")).unwrap_or(false)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (path, locale) = asset(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let locale = locale.unwrap_or_else(|| "en-US".into());
    let display_id = path_parts(url).last().cloned().unwrap_or_default();
    let body = json!([{
        "name": "getCMSAssetsUrlConfig",
        "params": {"language": locale.replace('-', "_"), "query": {"assetName": {"$in": path}}},
    }]);
    let resp = http.post_json("https://weather.com/api/v1/p/redux-dal", &body, &[("Content-Type", "application/json")]).await?;
    let v: Value = resp["dal"]["getCMSAssetsUrlConfig"]
        .as_object()
        .and_then(|m| m.values().next())
        .and_then(|x| x["data"].as_array()?.first().cloned())
        .ok_or_else(|| ExtractError::unavailable("The Weather Channel: video not found"))?;
    let id = jstr(&v, &["id"]).unwrap_or_else(|| display_id.clone());
    let mut seen: Vec<String> = Vec::new();
    let mut formats = Vec::new();
    let mut thumbnails = Vec::new();
    for (vid, u) in v["variants"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().map(str::trim).filter(|u| !u.is_empty()) else { continue };
        if seen.iter().any(|s| s == u) {
            continue;
        }
        seen.push(u.to_string());
        let ext = url_ext(u);
        match ext.as_deref() {
            Some("jpg" | "jpeg" | "png") => thumbnails.push(Thumbnail { url: u.to_string(), width: None, height: None }),
            _ if is_theplatform(u) => {
                let sep = if u.contains('?') { '&' } else { '?' };
                if let Ok((_, smil)) = http.get_text(&format!("{u}{sep}format=SMIL&mbr=true&formats=M3U,MPEG4"), &[]).await {
                    formats.extend(smil_formats(&smil));
                }
            }
            Some("m3u8") => formats.push(Format::hls(vid, u)),
            Some("f4m") => {}
            _ if u.starts_with("http") => {
                let ext = ext.unwrap_or_else(|| "mp4".into());
                let n = formats.iter().filter(|f: &&Format| f.format_id.starts_with("http")).count();
                formats.push(Format::http(&if n == 0 { format!("http-{ext}") } else { format!("http-{ext}-{n}") }, u, &ext));
            }
            _ => {}
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("The Weather Channel: this video has no playable files"));
    }
    let mut subtitles = BTreeMap::new();
    if let Some(cc) = jstr(&v, &["cc_url"]) {
        subtitles.insert(locale[..2].to_string(), vec![Subtitle { url: cc, ext: url_ext(&jstr(&v, &["cc_url"]).unwrap_or_default()).unwrap_or_else(|| "vtt".into()), name: None }]);
    }
    let ts = jstr(&v, &["publishdate"]).as_deref().and_then(unix_from_iso);
    Ok(Extracted::Video(Media {
        title: jstr(&v, &["title"]).or_else(|| jstr(&v, &["seometa", "title"])).unwrap_or_else(|| display_id.clone()),
        id,
        extractor: "theweatherchannel".into(),
        webpage_url: url.to_string(),
        description: jstr(&v, &["description"]).or_else(|| jstr(&v, &["seometa", "description"])).or_else(|| jstr(&v, &["seometa", "og:description"])),
        duration: jstr(&v, &["duration"]).as_deref().and_then(parse_duration),
        uploader: jstr(&v, &["providername"]),
        uploader_id: jstr(&v, &["providerid"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_smil() {
        let (p, l) = asset("https://weather.com/storms/hurricane/video/invest-95l-in-atlantic-has-a-medium-chance-of-development").unwrap();
        assert_eq!((p.as_str(), l), ("/storms/hurricane/video/invest-95l-in-atlantic-has-a-medium-chance-of-development", None));
        let (p, l) = asset("https://weather.com/en-CA/international/videos/video/unidentified-object-falls-from-sky-in-india").unwrap();
        assert_eq!(l.as_deref(), Some("en-CA"));
        assert_eq!(p, "/en-CA/international/videos/video/unidentified-object-falls-from-sky-in-india");
        assert!(asset("https://weather.com/weather/today/l/Seattle").is_none());
        assert!(asset("https://weather.com/storms/hurricane/video").is_none());
        let smil = r#"<smil><body><seq><video src="https://tp/a_1200.mp4" system-bitrate="1200000" height="720" width="1280"/><video src="https://tp/m.m3u8"/></seq></body></smil>"#;
        let f = smil_formats(smil);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["tp-1200", "tp-hls"]);
        assert_eq!(f[0].height, Some(720));
    }
}
