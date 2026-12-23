//! phoenix (`phoenix.de/...-a-<id>.html`), the ARD/ZDF events channel: the article document names the video (or a
//! YouTube embed, handed to dx's YouTube extractor); the media player's details document names the content id,
//! whose PTMD document on `tmd.phoenix.de` (ZDF's format) lists the MP4 files, the HLS ladder and subtitles. The
//! article API refuses requests from outside Germany ("access denied"): GEO_BLOCKED.

use super::common::{re, unique_ids};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn article_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?phoenix\.de/(?:[^/?#]+/)*[^/?#&]*-a-(\d+)\.html").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    article_id(url).is_some()
}

fn iso3(lang: &str) -> String {
    match lang {
        "de" => "deu".into(),
        "en" => "eng".into(),
        "fr" => "fra".into(),
        l => l.to_string(),
    }
}

/// Formats and subtitles of a PTMD document (as in ZDF's and 3sat's extractors).
fn ptmd(p: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let tbr_re = regex::Regex::new(r"_(\d+)k_").unwrap();
    let mut formats: Vec<Format> = Vec::new();
    for prio in p["priorityList"].as_array().into_iter().flatten() {
        for form in prio["formitaeten"].as_array().into_iter().flatten() {
            let ftype = jstr(form, &["type"]);
            for q in form["qualities"].as_array().into_iter().flatten() {
                for t in q["audio"]["tracks"].as_array().into_iter().flatten() {
                    let Some(u) = jstr(t, &["uri"]).filter(|u| u.starts_with("http")) else { continue };
                    if formats.iter().any(|f| f.url == u) {
                        continue;
                    }
                    let ext = url_ext(&u).unwrap_or_default();
                    let mut f = match ext.as_str() {
                        "m3u8" => Format::hls("hls", &u),
                        "mp4" | "webm" => {
                            let id = ["http".to_string()].into_iter().chain(ftype.clone()).collect::<Vec<_>>().join("-");
                            let mut f = Format::http(&id, &u, &ext);
                            f.height = jnum(q, &["highestVerticalResolution"]).map(|h| h as u32);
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
    unique_ids(&mut formats);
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
    let id = article_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://www.phoenix.de/response/id/{id}");
    let article = match http.get_json(&api, &[("Referer", url)]).await {
        Err(e) if e.code == "HTTP_FORBIDDEN" => {
            return Err(ExtractError::new("GEO_BLOCKED", "phoenix.de: the article API answers \"access denied\" outside Germany"))
        }
        r => r?,
    };
    let video = &article["absaetze"][0];
    let title = jstr(video, &["titel"]).or_else(|| jstr(&article, &["subtitel"]));
    if video["typ"].as_str() == Some("video-youtube") {
        let yt = jstr(video, &["id"]).ok_or_else(|| ExtractError::parse("phoenix.de: YouTube embed without id"))?;
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") });
    }
    let vid = jstr(video, &["basename"]).or_else(|| jstr(video, &["content"])).ok_or_else(|| ExtractError::unavailable("phoenix.de: no video in this article"))?;
    let details = http
        .get_json(
            &format!("https://www.phoenix.de/php/mediaplayer/data/beitrags_details.php?ak=web&ptmd=true&id={}&profile=player2", crate::extract::util::enc(&vid)),
            &[("Referer", url)],
        )
        .await?;
    let nielsen = &details["tracking"]["nielsen"]["content"];
    let content_id = jstr(nielsen, &["assetid"]).ok_or_else(|| ExtractError::unavailable("phoenix.de: no content id"))?;
    let p = http.get_json(&format!("https://tmd.phoenix.de/tmd/2/android_native_6/vod/ptmd/phoenix/{content_id}"), &[]).await?;
    let (formats, subtitles) = ptmd(&p);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("phoenix.de: no playable files"));
    }
    let ts = jstr(&details, &["editorialDate"]).and_then(|d| unix_from_iso(&d));
    let mut thumbnails: Vec<Thumbnail> = Vec::new();
    for (k, u) in details["teaserImageRef"]["layouts"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str() else { continue };
        let u = crate::extract::util::url_join("https://www.phoenix.de/", u);
        let wh = regex::Regex::new(r"^(\d+)x(\d+)$").ok().and_then(|r| r.captures(k));
        thumbnails.push(Thumbnail {
            url: u,
            width: wh.as_ref().and_then(|c| c[1].parse().ok()),
            height: wh.as_ref().and_then(|c| c[2].parse().ok()),
        });
    }
    thumbnails.sort_by_key(|t| t.width.unwrap_or(0));
    Ok(Extracted::Video(Media {
        id: content_id,
        title: title.or_else(|| jstr(&details, &["title"])).unwrap_or_else(|| id.clone()),
        extractor: "phoenix.de".into(),
        webpage_url: url.to_string(),
        description: jstr(&details, &["leadParagraph"]),
        duration: jnum(nielsen, &["length"]).or_else(|| jnum(&p, &["attributes", "duration", "value"]).map(|d| d / 1000.0)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(&details, &["tvService"]),
        channel: jstr(nielsen, &["program"]),
        thumbnail: thumbnails.last().map(|t| t.url.clone()),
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
    fn urls_and_ptmd() {
        assert_eq!(article_id("https://www.phoenix.de/sendungen/dokumentationen/spitzbergen-a-893349.html").as_deref(), Some("893349"));
        assert_eq!(article_id("https://www.phoenix.de/entwicklungen-in-russland-a-2044720.html").as_deref(), Some("2044720"));
        assert!(matches("https://www.phoenix.de/sendungen/dokumentationen/gesten-der-maechtigen-i-a-89468.html?ref=suche"));
        assert!(!matches("https://www.phoenix.de/sendungen/dokumentationen.html"));
        let p = serde_json::json!({"priorityList":[{"formitaeten":[{"type":"h264_aac_mp4_http_na_na","qualities":[
            {"highestVerticalResolution":720,"mimeCodec":"avc1.4d401f, mp4a.40.2","audio":{"tracks":[{"uri":"https://x/a_3360k_p36v15.mp4","class":"main","language":"deu"}]}},
            {"audio":{"tracks":[{"uri":"https://x/m.m3u8","class":"main","language":"deu"}]}}]}]}],
            "captions":[{"uri":"https://x/s.vtt","language":"deu","format":"webvtt"}]});
        let (f, s) = ptmd(&p);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].height, f[0].tbr), (Some(720), Some(3360.0)));
        assert_eq!(f[1].format_id, "hls");
        assert_eq!(s["deu"][0].ext, "vtt");
    }
}
