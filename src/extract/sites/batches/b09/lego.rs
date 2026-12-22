//! LEGO videos (`lego.com/<locale>/.../videos/.../<slug>-<32 hex id>`) through LEGO's media-player service: MP4
//! renditions (Lowest..Highest), HLS where offered, and SRT subtitles. Some videos play only in some countries
//! (GEO_BLOCKED).

use crate::extract::util::{host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

/// (locale, 32-hex id).
fn ids(url: &str) -> Option<(String, String)> {
    if host(url) != "lego.com" {
        return None;
    }
    let p = path_parts(url);
    let locale = p.first()?;
    let lb = locale.as_bytes();
    let locale_ok = lb.len() == 5 && lb[2] == b'-' && locale.chars().enumerate().all(|(i, c)| i == 2 || c.is_ascii_lowercase());
    if !locale_ok || !p.iter().skip(1).take(p.len().saturating_sub(2)).any(|s| s == "videos") {
        return None;
    }
    let last = p.last()?;
    let (_, id) = last.rsplit_once('-')?;
    (id.len() == 32 && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))).then(|| (locale.clone(), id.to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// `55492d823b1b4d5e985787fa8c2973b1` -> `55492d82-3b1b-4d5e-9857-87fa8c2973b1`.
fn dashed(id: &str) -> String {
    format!("{}-{}-{}-{}-{}", &id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..])
}

/// (abr, height, width) of a named quality.
fn quality(q: &str) -> Option<(f64, u32, u32)> {
    Some(match q {
        "Lowest" => (64.0, 180, 320),
        "Low" => (64.0, 270, 480),
        "Medium" => (96.0, 360, 640),
        "High" => (128.0, 540, 960),
        "Highest" => (128.0, 720, 1280),
        _ => return None,
    })
}

fn rank(q: &str) -> i32 {
    ["Lowest", "Low", "Medium", "High", "Highest"].iter().position(|x| *x == q).map(|p| p as i32).unwrap_or(-1)
}

fn formats(item: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for s in item["VideoFormats"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["Url"]) else { continue };
        let fmt = jstr(s, &["Format"]).unwrap_or_default();
        match fmt.as_str() {
            "F4M" => continue,
            "M3U8" => out.push(Format::hls("M3U8", &u)),
            _ => {
                let q = jstr(s, &["Quality"]).unwrap_or_default();
                let id = [fmt.as_str(), q.as_str()].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join("-");
                let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| fmt.to_ascii_lowercase());
                let mut f = Format::http(&id, &u, if ext.is_empty() { "mp4" } else { &ext });
                if let Some((abr, h, w)) = quality(&q) {
                    f.abr = Some(abr);
                    f.height = Some(h);
                    f.width = Some(w);
                }
                f.preference = Some(rank(&q));
                out.push(f);
            }
        }
    }
    out
}

fn subtitles(video: &Value, locale: &str) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out = BTreeMap::new();
    let sub = jstr(video, &["SubFileId"]).unwrap_or_default();
    if sub.is_empty() || sub == "00000000-0000-0000-0000-000000000000" {
        return out;
    }
    let num = |k: &str| match &video[k] {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    if let (Some(path), Some(inv), Some(file), Some(ver)) = (num("NetstoragePath"), num("InvariantId"), num("VideoFileId"), num("VideoVersion")) {
        out.insert(
            locale[..2].to_string(),
            vec![Subtitle {
                url: format!("https://lc-mediaplayerns-live-s.legocdn.com/public/{path}/{inv}_{file}_{locale}_{ver}_sub.srt"),
                ext: "srt".into(),
                name: None,
            }],
        );
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (locale, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (l, c) = locale.split_once('-').unwrap_or((&locale, ""));
    let locale = format!("{l}-{}", c.to_ascii_uppercase());
    let api = format!("https://services.slingshot.lego.com/mediaplayer/v2?videoId={}_{locale}", dashed(&id));
    let item = match http.get_json(&api, &[]).await {
        Ok(v) => v,
        Err(e) if e.code == "GEO_BLOCKED" => return Err(ExtractError::new("GEO_BLOCKED", format!("LEGO: this video plays only in {}", c.to_ascii_uppercase()))),
        Err(e) => return Err(e),
    };
    let video = &item["Video"];
    let formats = formats(&item);
    if formats.is_empty() {
        if video["IsGeoBlocked"].as_bool() == Some(true) {
            return Err(ExtractError::new("GEO_BLOCKED", "LEGO: this video is not available in your country"));
        }
        return Err(ExtractError::unavailable("LEGO: no video files for this video"));
    }
    let thumb = jstr(video, &["GeneratedCoverImage"]).or_else(|| jstr(video, &["GeneratedThumbnail"]));
    Ok(Extracted::Video(Media {
        id: jstr(video, &["Id"]).unwrap_or(id),
        title: jstr(video, &["Title"]).unwrap_or_default(),
        extractor: "lego".into(),
        webpage_url: url.to_string(),
        description: jstr(video, &["Description"]),
        duration: jnum(video, &["Length"]).or_else(|| jstr(video, &["Length"]).and_then(|s| s.parse().ok())),
        age_limit: jnum(video, &["AgeFrom"]).map(|a| a as u32),
        thumbnails: thumb.iter().map(|u| Thumbnail { url: u.clone(), width: None, height: None }).collect(),
        thumbnail: thumb,
        subtitles: subtitles(video, &locale),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert_eq!(
            ids("http://www.lego.com/en-us/videos/themes/club/blocumentary-kawaguchi-55492d823b1b4d5e985787fa8c2973b1"),
            Some(("en-us".into(), "55492d823b1b4d5e985787fa8c2973b1".into()))
        );
        assert!(matches("https://www.lego.com/nl-nl/kids/videos/classic/creative-storytelling-the-little-puppy-aa24f27c7d5242bc86102ebdc0f24cba"));
        assert!(matches("http://www.lego.com/nl-nl/videos/themes/nexoknights/episode-20-kingdom-of-heroes-13bdc2299ab24d9685701a915b3d71e7##sp=399"));
        assert!(!matches("https://www.lego.com/en-us/product/x-55492d823b1b4d5e985787fa8c2973b1"));
        assert_eq!(dashed("55492d823b1b4d5e985787fa8c2973b1"), "55492d82-3b1b-4d5e-9857-87fa8c2973b1");
        let item = serde_json::json!({"VideoFormats": [
            {"Url": "https://x/a_256.mp4", "Quality": "Lowest", "Format": "Mp4"},
            {"Url": "https://x/a.f4m", "Format": "F4M"},
            {"Url": "https://x/a.m3u8", "Format": "M3U8"}
        ]});
        let f = formats(&item);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].ext.as_str()), ("Mp4-Lowest", Some(180), "mp4"));
        let w = formats(&serde_json::json!({"VideoFormats": [{"Url": "https://x/a_256.webm", "Quality": "Low", "Format": "WebM"}]}));
        assert_eq!(w[0].ext, "webm");
        let v = serde_json::json!({"SubFileId": "1", "NetstoragePath": "aa/bb", "InvariantId": "inv", "VideoFileId": "vf", "VideoVersion": 1});
        assert_eq!(subtitles(&v, "nl-NL")["nl"][0].url, "https://lc-mediaplayerns-live-s.legocdn.com/public/aa/bb/inv_vf_nl-NL_1_sub.srt");
    }
}
