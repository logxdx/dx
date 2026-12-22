//! Adobe TV videos (`video.tv.adobe.com/v/<id>`): the MP4s and HLS in the player page's `bridge` object, with its
//! WebVTT translations.

use super::common::{clean_html, js_after};
use crate::extract::util::{abs_url, jnum, jstr, ju64, unix_from_iso, url_ext, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use std::collections::BTreeMap;

fn video_id(url: &str) -> Option<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://video\.tv\.adobe\.com/v/(\d+)").unwrap()).captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// ISO 639-2 names Adobe uses (`language_medium`) as two-letter codes.
fn lang2(medium: &str) -> Option<&'static str> {
    Some(match medium {
        "eng" => "en",
        "fre" | "fra" => "fr",
        "ger" | "deu" => "de",
        "jpn" => "ja",
        "spa" => "es",
        "ita" => "it",
        "por" => "pt",
        "kor" => "ko",
        "chi" | "zho" => "zh",
        "dut" | "nld" => "nl",
        "rus" => "ru",
        "swe" => "sv",
        "dan" => "da",
        "fin" => "fi",
        "nor" => "no",
        "pol" => "pl",
        "tur" => "tr",
        "cze" | "ces" => "cs",
        _ => return None,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let data = js_after(&page, r"var\s+bridge\s*=").ok_or_else(|| ExtractError::unavailable(format!("Adobe TV: video {id} not found")))?;
    let mut formats = Vec::new();
    for s in data["sources"].as_array().into_iter().flatten() {
        if jstr(s, &["format"]).as_deref() == Some("playlist") {
            continue;
        }
        let Some(src) = jstr(s, &["src"]).map(|u| abs_url(&u)).filter(|u| u.starts_with("http")) else { continue };
        let fid = [jstr(s, &["format"]), jstr(s, &["label"])].into_iter().flatten().collect::<Vec<_>>().join("-");
        let fid = if fid.is_empty() { format!("f{}", formats.len()) } else { fid };
        let mut f = if url_ext(&src).as_deref() == Some("m3u8") { Format::hls(&fid, &src) } else { Format::http(&fid, &src, url_ext(&src).as_deref().unwrap_or("mp4")) };
        f.height = ju64(s, &["height"]).map(|h| h as u32);
        f.width = ju64(s, &["width"]).map(|w| w as u32);
        f.tbr = jnum(s, &["bitrate"]);
        f.filesize = ju64(s, &["kilobytes"]).map(|k| k * 1000);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("Adobe TV: video {id} has no playable source")));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for t in data["translations"].as_array().into_iter().flatten() {
        let Some(u) = jstr(t, &["vttPath"]).map(|u| abs_url(&u)) else { continue };
        let lang = jstr(t, &["language_w3c"])
            .or_else(|| jstr(t, &["language_medium"]).and_then(|m| lang2(&m).map(str::to_string)))
            .unwrap_or_else(|| "und".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(t, &["language"]) });
    }
    let duration = data["sources"].as_array().into_iter().flatten().find_map(|s| jnum(s, &["duration"])).map(|d| d / 1000.0);
    let ts = jstr(&data, &["video", "uploadDate"]).and_then(|d| unix_from_iso(&d));
    let creator = [jstr(&data, &["video", "creatorFirstName"]), jstr(&data, &["video", "creatorLastName"])].into_iter().flatten().collect::<Vec<_>>().join(" ");
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&data, &["title"]).map(|t| clean_html(&t)).unwrap_or(id),
        extractor: "adobetv".into(),
        webpage_url: url.into(),
        description: jstr(&data, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        thumbnail: jstr(&data, &["video", "poster"]).map(|p| abs_url(&p)),
        duration,
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: (!creator.is_empty()).then_some(creator),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("https://video.tv.adobe.com/v/2456").as_deref(), Some("2456"));
        assert_eq!(super::video_id("https://video.tv.adobe.com/v/3463980/adobe-acrobat").as_deref(), Some("3463980"));
        assert_eq!(super::video_id("https://tv.adobe.com/"), None);
        assert_eq!(super::lang2("ger"), Some("de"));
    }
}
