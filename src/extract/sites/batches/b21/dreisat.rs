//! 3sat (`3sat.de/<section>/.../<slug>.html`): the page's ZDF player names the content document and the player's
//! API token; the video's PTMD document (the same format ZDF serves) lists its MP4/WebM files, HLS ladder and
//! subtitles. Some films play only in Germany, Austria and Switzerland: those answer GEO_BLOCKED from elsewhere.

use super::common::search;
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_join};
use crate::extract::{Chapter, ExtractError, Extracted, Format, Http, Media, Protocol, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

fn video_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://(?:www\.)?3sat\.de/(?:[^/?#]+/)*([^/?#&]+)\.html").ok()?.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// `16:9` as a width/height ratio.
fn aspect(s: &str) -> Option<f64> {
    let c = crate::extract::util::regex_cached(r"^(\d+):(\d+)").ok()?.captures(s)?;
    Some(c[1].parse::<f64>().ok()? / c[2].parse::<f64>().ok()?)
}

/// ISO 639-2 for the two-letter codes PTMD tracks carry.
fn iso3(lang: &str) -> String {
    match lang {
        "de" => "deu".into(),
        "en" => "eng".into(),
        "fr" => "fra".into(),
        l => l.to_string(),
    }
}

/// Formats and subtitles of a PTMD document.
fn ptmd(p: &Value, ratio: Option<f64>) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let tbr_re = crate::extract::util::regex_cached(r"_(\d+)k_").unwrap();
    let mut seen: Vec<String> = Vec::new();
    let mut formats = Vec::new();
    for prio in p["priorityList"].as_array().into_iter().flatten() {
        for form in prio["formitaeten"].as_array().into_iter().flatten() {
            let ftype = jstr(form, &["type"]);
            for q in form["qualities"].as_array().into_iter().flatten() {
                for t in q["audio"]["tracks"].as_array().into_iter().flatten() {
                    let Some(u) = jstr(t, &["uri"]).filter(|u| u.starts_with("http")) else { continue };
                    if seen.contains(&u) {
                        continue;
                    }
                    seen.push(u.clone());
                    let ext = crate::extract::util::url_ext(&u).unwrap_or_default();
                    let mut f = match ext.as_str() {
                        "m3u8" => Format::hls("hls", &u),
                        "mp4" | "webm" => {
                            let id = ["http".to_string()].into_iter().chain(ftype.clone()).collect::<Vec<_>>().join("-");
                            let mut f = Format::http(&id, &u, &ext);
                            f.height = jnum(q, &["highestVerticalResolution"]).map(|h| h as u32);
                            f.width = f.height.zip(ratio).map(|(h, r)| (h as f64 * r).round() as u32);
                            if let Some(c) = jstr(q, &["mimeCodec"]) {
                                let (v, a) = crate::extract::util::split_codecs(&c);
                                f.vcodec = v;
                                f.acodec = a;
                            }
                            f.filesize = jnum(t, &["filesize"]).map(|n| n as u64);
                            f.tbr = tbr_re.captures(&u).and_then(|c| c[1].parse().ok());
                            f
                        }
                        _ => continue,
                    };
                    let class = jstr(t, &["class"]).unwrap_or_else(|| "main".into());
                    let lang = iso3(&jstr(t, &["language"]).unwrap_or_else(|| "deu".into()).to_ascii_lowercase());
                    // The main German soundtrack first; audio description after it.
                    f.preference = Some(if class == "ad" {
                        -10
                    } else if lang == "deu" && class == "main" {
                        0
                    } else if lang == "deu" {
                        -1
                    } else {
                        -3
                    });
                    f.format_note = Some(class.clone());
                    f.language = Some(if class == "ad" { format!("{lang}-ad") } else { lang });
                    formats.push(f);
                }
            }
        }
    }
    super::common::unique_ids(&mut formats);
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in p["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["uri"]).filter(|u| u.starts_with("http")) else { continue };
        let lang = jstr(c, &["language"]).unwrap_or_else(|| "deu".into());
        let ext = if u.ends_with(".vtt") || jstr(c, &["format"]).as_deref() == Some("webvtt") { "vtt" } else { "ttml" };
        let list = subs.entry(lang).or_default();
        if !list.iter().any(|s| s.url == u) {
            list.push(Subtitle { url: u, ext: ext.into(), name: jstr(c, &["class"]) });
        }
    }
    (formats, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let raw = search(&page, &[r#"(?s)data-zdfplayer-jsb='(\{.*?\})'"#, r#"(?s)data-zdfplayer-jsb="(\{.*?\})""#])
        .ok_or_else(|| ExtractError::unavailable("3sat: no video on this page"))?;
    let player: Value = serde_json::from_str(&crate::extract::util::html_unescape(&raw)).map_err(|_| ExtractError::parse("3sat: bad player data"))?;
    let content_url = jstr(&player, &["content"]).ok_or_else(|| ExtractError::parse("3sat: no content link"))?;
    let auth = format!("Bearer {}", jstr(&player, &["apiToken"]).unwrap_or_default());
    let content = http.get_json(&content_url, &[("Api-Auth", &auth)]).await?;
    let target = &content["mainVideoContent"]["http://zdf.de/rels/target"];
    let tpl = ["http://zdf.de/rels/streams/ptmd", "http://zdf.de/rels/streams/ptmd-template"]
        .iter()
        .find_map(|k| jstr(&target["streams"]["default"], &[k]).or_else(|| jstr(target, &[k])))
        .ok_or_else(|| ExtractError::unavailable("3sat: no video stream on this page (expired or not yet online)"))?;
    let ptmd_url = url_join(&content_url, &tpl.replace("{playerId}", "android_native_6"));
    let p = http.get_json(&ptmd_url, &[("Api-Auth", &auth)]).await?;
    let ratio = jstr(target, &["aspectRatio"]).and_then(|a| aspect(&a));
    let (formats, subtitles) = ptmd(&p, ratio);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("3sat: no streams for this video"));
    }
    let geo = jstr(&p, &["attributes", "geoLocation", "value"]);
    if geo.as_deref().is_some_and(|g| g != "none" && !g.is_empty()) {
        if let Some(f) = formats.iter().find(|f| f.protocol == Protocol::Https) {
            if let Err(e) = http.probe(&f.url, &[("Range", "bytes=0-0")]).await {
                if e.code == "HTTP_FORBIDDEN" {
                    let area = if geo.as_deref() == Some("dach") { "Germany, Austria and Switzerland" } else { "Germany" };
                    return Err(ExtractError::new("GEO_BLOCKED", format!("3sat: this video plays only in {area} (try --proxy)")));
                }
            }
        }
    }
    let mut thumbnails: Vec<Thumbnail> = Vec::new();
    if let Some(l) = content["teaserImageRef"]["layouts"].as_object() {
        let dim = crate::extract::util::regex_cached(r"^(\d+)x(\d+)$").unwrap();
        for (k, v) in l {
            let Some(u) = v.as_str().filter(|u| u.starts_with("http")) else { continue };
            let c = dim.captures(k);
            thumbnails.push(Thumbnail { url: u.into(), width: c.as_ref().and_then(|c| c[1].parse().ok()), height: c.as_ref().and_then(|c| c[2].parse().ok()) });
        }
        thumbnails.sort_by_key(|t| t.width.unwrap_or(0) * t.height.unwrap_or(0));
    }
    let duration = jnum(target, &["duration"]).or_else(|| jnum(&p, &["attributes", "duration", "value"]).map(|ms| ms / 1000.0));
    let mut chapters: Vec<Chapter> = Vec::new();
    for a in target["streamAnchorTag"].as_array().into_iter().flatten() {
        let (Some(start), Some(title)) = (jnum(a, &["anchorOffset"]), jstr(a, &["anchorLabel"])) else { continue };
        chapters.push(Chapter { start_time: start, end_time: 0.0, title });
    }
    for i in 0..chapters.len() {
        chapters[i].end_time = chapters.get(i + 1).map(|c| c.start_time).or(duration).unwrap_or(chapters[i].start_time);
    }
    let ts = jstr(&content, &["editorialDate"]).and_then(|t| unix_from_iso(&t));
    let basename = jstr(&p, &["basename"]).or_else(|| search(&ptmd_url, &[r"/vod/ptmd/[^/?#]+/(\w+)"]));
    Ok(Extracted::Video(Media {
        id: basename.unwrap_or(id),
        title: jstr(&content, &["title"]).or_else(|| jstr(&content, &["teaserHeadline"])).unwrap_or_default(),
        extractor: "3sat".into(),
        webpage_url: url.into(),
        description: jstr(&content, &["leadParagraph"]).or_else(|| jstr(&content, &["teasertext"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration,
        channel: jstr(&content, &["programmeItem", "0", "http://zdf.de/rels/target", "http://zdf.de/rels/cmdm/series", "seriesTitle"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
        thumbnails,
        chapters,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ptmd() {
        assert_eq!(video_id("https://www.3sat.de/film/ab-18/ab-18---mein-fremdes-ich-100.html").as_deref(), Some("ab-18---mein-fremdes-ich-100"));
        assert_eq!(video_id("https://www.3sat.de/wissen/nano/nano-21-mai-2019-102.html").as_deref(), Some("nano-21-mai-2019-102"));
        assert!(!matches("https://www.3sat.de/"));
        let p = serde_json::json!({"priorityList": [{"formitaeten": [{"type": "h264_aac_mp4_http_na_na", "qualities": [
            {"highestVerticalResolution": 720, "mimeCodec": "avc1.4d401f, mp4a.40.2", "audio": {"tracks": [{"uri": "https://a/x_3360k_p36v17.mp4", "class": "main", "language": "deu"}]}},
            {"audio": {"tracks": [{"uri": "https://a/m.m3u8", "class": "ad", "language": "deu"}]}}]}]}],
            "captions": [{"uri": "https://a/s.vtt", "language": "deu", "class": "omu"}]});
        let (f, s) = ptmd(&p, Some(16.0 / 9.0));
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].format_id, "http-h264_aac_mp4_http_na_na");
        assert_eq!(f[0].width, Some(1280));
        assert_eq!(f[0].tbr, Some(3360.0));
        assert_eq!(f[1].language.as_deref(), Some("deu-ad"));
        assert_eq!(s["deu"][0].ext, "vtt");
    }
}
