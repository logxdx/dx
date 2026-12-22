//! Wikimedia Commons media files (`commons.wikimedia.org/wiki/File:<name>`): the original upload and its transcodes
//! (WebM/VP9, MP4, ...) with subtitles, through the MediaWiki API. Wikimedia's robot policy asks automated clients to
//! name themselves instead of using a browser User-Agent (a browser one gets 403), so these requests say `dx/<version>`.

use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, ju64, mime_ext, split_codecs, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;

const UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

pub fn matches(url: &str) -> bool {
    file_name(url).is_some()
}

/// The file's page name after `File:`, still percent-encoded as in the link.
fn file_name(url: &str) -> Option<String> {
    if host(url) != "commons.wikimedia.org" {
        return None;
    }
    let u = url::Url::parse(url).ok()?;
    let name = u.path().strip_prefix("/wiki/File:")?;
    (!name.is_empty() && !name.contains('/')).then(|| name.to_string())
}

/// (ext, vcodec, acodec) from `video/webm; codecs="vp9, opus"`.
fn ext_and_codecs(ty: &str) -> (Option<String>, Option<String>, Option<String>) {
    let ext = mime_ext(ty).map(str::to_string);
    let codecs = Regex::new(r#"codecs="([^"]+)""#).unwrap().captures(ty).map(|c| c[1].to_string());
    let (v, a) = codecs.map(|c| split_codecs(&c)).unwrap_or((None, None));
    // An audio MIME type with no codec list is audio only.
    let v = v.or_else(|| ty.starts_with("audio/").then(|| "none".to_string()));
    (ext, v, a)
}

fn formats_from(vi: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(u) = jstr(vi, &["url"]).filter(|u| u.starts_with("http")) {
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "webm".into());
        let mut f = Format::http("source", &u, &ext).header("User-Agent", UA);
        f.width = ju64(vi, &["width"]).filter(|w| *w > 0).map(|w| w as u32);
        f.height = ju64(vi, &["height"]).filter(|h| *h > 0).map(|h| h as u32);
        f.filesize = ju64(vi, &["size"]);
        f.preference = Some(10);
        if matches!(ext.as_str(), "oga" | "mp3" | "flac" | "wav" | "opus") || jstr(vi, &["mime"]).is_some_and(|m| m.starts_with("audio/")) {
            f = f.audio_only(if ext == "mp3" { "mp3" } else { "vorbis" });
        }
        out.push(f);
    }
    for d in vi["derivatives"].as_array().into_iter().flatten() {
        let Some(u) = jstr(d, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if u == jstr(vi, &["url"]).unwrap_or_default() {
            continue;
        }
        let ty = jstr(d, &["type"]).unwrap_or_default();
        let (ext, v, a) = ext_and_codecs(&ty);
        let ext = ext.or_else(|| crate::extract::util::url_ext(&u)).unwrap_or_else(|| "webm".into());
        let id = jstr(d, &["transcodekey"]).unwrap_or_else(|| format!("{ext}-{}", out.len()));
        let mut f = Format::http(&id, &u, &ext).header("User-Agent", UA);
        f.vcodec = v;
        f.acodec = a;
        f.width = ju64(d, &["width"]).filter(|w| *w > 0).map(|w| w as u32);
        f.height = ju64(d, &["height"]).filter(|h| *h > 0).map(|h| h as u32);
        f.tbr = jnum(d, &["bandwidth"]).map(|b| b / 1000.0);
        out.push(f);
    }
    out
}

fn strip_html(s: &str) -> String {
    let t = Regex::new(r"(?s)<[^>]+>").unwrap().replace_all(s, "");
    html_unescape(t.trim())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let name = file_name(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let title = url::form_urlencoded::parse(format!("t={}", name.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or(name.clone());
    let api = format!(
        "https://commons.wikimedia.org/w/api.php?action=query&format=json&titles={}&prop=videoinfo&viprop={}",
        crate::extract::util::enc(&format!("File:{title}")),
        crate::extract::util::enc("timestamp|user|url|size|mime|derivatives|timedtext|extmetadata"),
    );
    let j = http.get_json(&api, &[("User-Agent", UA)]).await?;
    let page = j["query"]["pages"].as_object().and_then(|m| m.values().next()).cloned().ok_or_else(|| ExtractError::parse("Wikimedia: unexpected API answer"))?;
    if page.get("missing").is_some() {
        return Err(ExtractError::unavailable("Wikimedia Commons: no such file"));
    }
    let vi = page["videoinfo"].get(0).cloned().ok_or_else(|| ExtractError::unavailable("Wikimedia Commons: this file is not audio or video"))?;
    let formats = formats_from(&vi);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Wikimedia Commons: no playable file"));
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in vi["timedtext"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = jstr(s, &["type"]).map(|t| if t.contains("vtt") { "vtt" } else if t.contains("srt") || t.contains("subrip") { "srt" } else { "vtt" }).unwrap_or("vtt");
        let lang = jstr(s, &["srclang"]).unwrap_or_else(|| "unk".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: ext.into(), name: jstr(s, &["label"]) });
    }
    let em = &vi["extmetadata"];
    let ts = jstr(&vi, &["timestamp"]).as_deref().and_then(unix_from_iso);
    let fallback_title = title.trim_start_matches("File:").rsplit_once('.').map(|(b, _)| b.to_string()).unwrap_or(title.clone()).replace('_', " ");
    Ok(Extracted::Video(Media {
        id: jstr(&page, &["pageid"]).unwrap_or_else(|| name.clone()),
        title: jstr(em, &["ObjectName", "value"]).map(|t| strip_html(&t)).filter(|t| !t.is_empty()).unwrap_or(fallback_title),
        extractor: "wikimedia.org".into(),
        webpage_url: url.to_string(),
        description: jstr(em, &["ImageDescription", "value"]).map(|d| strip_html(&d)).filter(|d| !d.is_empty()),
        uploader: jstr(&vi, &["user"]),
        duration: jnum(&vi, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: jstr(em, &["Categories", "value"]).map(|c| c.split('|').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_formats() {
        assert_eq!(
            file_name("https://commons.wikimedia.org/wiki/File:Two-toed_sloth_rail_walking_%E4%BA%8C%E8%B6%BE%E6%A8%B9%E7%8D%BA%E7%88%AC%E8%A1%8C_(HD).webm").as_deref(),
            Some("Two-toed_sloth_rail_walking_%E4%BA%8C%E8%B6%BE%E6%A8%B9%E7%8D%BA%E7%88%AC%E8%A1%8C_(HD).webm")
        );
        assert!(file_name("https://commons.wikimedia.org/wiki/Main_Page").is_none());
        assert!(file_name("https://en.wikipedia.org/wiki/File:X.webm").is_none());
        let vi = json!({"url":"https://upload.wikimedia.org/a.webm","width":1920,"height":1080,"size":48727669,
            "derivatives":[{"src":"https://upload.wikimedia.org/t/a.webm.240p.vp9.webm","type":"video/webm; codecs=\"vp9, opus\"","transcodekey":"240p.vp9.webm","width":426,"height":240,"bandwidth":264024}]});
        let f = formats_from(&vi);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].filesize), ("source", Some(1080), Some(48727669)));
        assert_eq!((f[1].vcodec.as_deref(), f[1].acodec.as_deref(), f[1].tbr), (Some("vp9"), Some("opus"), Some(264.024)));
        assert_eq!(f[1].http_headers.get("User-Agent").map(String::as_str), Some(UA));
        assert_eq!(ext_and_codecs("audio/ogg").1.as_deref(), Some("none"));
    }
}
