//! RTV Slovenija's 365 archive (`365.rtvslo.si/arhiv/<show>/<id>`, `4d.rtvslo.si/...`, `rtvslo.si/rtv365/arhiv/<id>`)
//! through the AVA API (`getRecordingDrm` for the metadata and a JWT, `getMedia` for the streams), and show pages
//! (`365.rtvslo.si/oddaja/<show>/<id>`) as playlists of their archive links. Geo-blocked recordings answer with an
//! `intermission.mp4` placeholder: GEO_BLOCKED.

use crate::extract::util::{html_title, jnum, jstr, meta, path_parts, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const API: &str = "https://api.rtvslo.si/ava";
const CLIENT_ID: &str = "82013fb3a531d5414f478747c1aca622";

#[derive(Debug, PartialEq)]
enum Target {
    Recording(String),
    Show(String),
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn target(url: &str) -> Option<Target> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let h = u.host_str()?.to_ascii_lowercase();
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match (h.as_str(), p.as_slice()) {
        ("365.rtvslo.si" | "4d.rtvslo.si", ["arhiv", _show, id, ..]) if digits(id) => Some(Target::Recording(id.to_string())),
        ("rtvslo.si" | "www.rtvslo.si", ["rtv365", "arhiv", id, ..]) if digits(id) => Some(Target::Recording(id.to_string())),
        ("365.rtvslo.si" | "4d.rtvslo.si", ["oddaja", _show, id, ..]) if digits(id) => Some(Target::Show(id.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Recording(id) => recording(http, &id).await,
        Target::Show(id) => show(http, url, &id).await,
    }
}

fn formats(media: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(u) = jstr(media, &["addaptiveMedia", "hls_sec"]).filter(|u| u.starts_with("http")) {
        out.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(media, &["addaptiveMedia_sl", "hls_sec"]).filter(|u| u.starts_with("http")) {
        let mut f = Format::hls("sign-hls", &u);
        f.format_note = Some("Sign language interpretation".into());
        f.preference = Some(-10);
        out.push(f);
    }
    let files = media["mediaFiles"].as_array().cloned().unwrap_or_default();
    for (i, mf) in files.iter().enumerate() {
        let Some(u) = jstr(mf, &["streams", "https"]).filter(|u| u.starts_with("http")) else { continue };
        let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
        let tbr = jnum(mf, &["bitrate"]).map(|b| if b > 10_000.0 { b / 1000.0 } else { b });
        let mut f = Format::http(&format!("http-{}", tbr.map(|t| t as u64).unwrap_or(i as u64)), &u, &ext);
        f.width = jnum(mf, &["width"]).filter(|w| *w > 0.0).map(|w| w as u32);
        f.height = jnum(mf, &["height"]).filter(|w| *w > 0.0).map(|w| w as u32);
        f.tbr = tbr;
        f.filesize = jnum(mf, &["filesize"]).map(|s| s as u64);
        if matches!(ext.as_str(), "mp3" | "m4a" | "aac" | "ogg") {
            f = f.audio_only(&ext);
        }
        out.push(f);
    }
    // A file's own HLS playlist only when the recording has no adaptive one.
    if out.iter().all(|f| f.format_id != "hls") {
        for (i, mf) in files.iter().enumerate() {
            if let Some(u) = jstr(mf, &["streams", "hls_sec"]).filter(|u| u.starts_with("http")) {
                out.push(Format::hls(&format!("hls-{i}"), &u));
            }
        }
    }
    out
}

async fn recording(http: &Http, id: &str) -> Result<Extracted> {
    let meta_v = http.get_json(&format!("{API}/getRecordingDrm/{id}?client_id={CLIENT_ID}"), &[]).await?;
    let m = &meta_v["response"];
    if !m.is_object() {
        return Err(ExtractError::unavailable(format!("RTV SLO: recording {id} does not exist")));
    }
    let jwt = jstr(m, &["jwt"]).ok_or_else(|| ExtractError::unavailable("RTV SLO: the site gave no access token for this recording"))?;
    let media_v = http.get_json(&format!("{API}/getMedia/{id}?client_id={CLIENT_ID}&jwt={jwt}"), &[]).await?;
    let media = &media_v["response"];
    let fmts = formats(media);
    if fmts.iter().any(|f| f.url.contains("intermission.mp4")) {
        return Err(ExtractError::new("GEO_BLOCKED", "RTV SLO: this recording is only available in Slovenia"));
    }
    if fmts.is_empty() {
        return Err(if jnum(media, &["geoblocked"]) == Some(1.0) {
            ExtractError::new("GEO_BLOCKED", "RTV SLO: this recording is only available in Slovenia")
        } else {
            ExtractError::unavailable("RTV SLO: clip not available")
        });
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let subs = if m["subs"].is_array() { &m["subs"] } else { &m["subtitles"] };
    for s in subs.as_array().into_iter().flatten() {
        let Some(file) = jstr(s, &["file"]) else { continue };
        let lang = match jstr(s, &["language"]).as_deref() {
            Some("Slovenski") => "sl".to_string(),
            Some(l) if !l.is_empty() => l.to_string(),
            _ => "und".to_string(),
        };
        let ext = jstr(s, &["format"]).map(|f| f.to_ascii_lowercase()).unwrap_or_else(|| "vtt".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: file, ext, name: None });
    }
    let ts = jstr(m, &["broadcastDate"]).or_else(|| jstr(m, &["publishDate"])).and_then(|d| crate::extract::util::unix_from_iso(&d));
    let webpage = match (jstr(m, &["canonical", "domain"]), jstr(m, &["canonical", "path"])) {
        (Some(d), Some(p)) => format!("{d}{p}"),
        _ => jstr(m, &["link"]).unwrap_or_else(|| format!("https://365.rtvslo.si/arhiv/oddaja/{id}")),
    };
    // The API's times are Slovenian local time, so only the date is kept.
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(m, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "rtvslo.si".into(),
        webpage_url: webpage,
        description: jstr(m, &["description"]).filter(|d| !d.is_empty()).or_else(|| jstr(m, &["showDescription"])),
        thumbnail: jstr(m, &["images", "orig"]).or_else(|| jstr(m, &["thumbnail_sec"])),
        duration: jstr(m, &["duration"]).and_then(|d| d.parse().ok()).or_else(|| jnum(m, &["duration"])),
        upload_date: ts.map(crate::extract::util::date_from_unix),
        channel: jstr(m, &["source"]),
        formats: fmts,
        subtitles,
        ..Default::default()
    }))
}

/// The show page's `/arhiv/...` links, once each, in order.
fn archive_links(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<a [^>]*\bhref="(/arhiv/[^"]+)""#).unwrap());
    let mut seen = std::collections::HashSet::new();
    re.captures_iter(html).map(|c| c[1].to_string()).filter(|l| seen.insert(l.clone())).collect()
}

async fn show(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let entries: Vec<Entry> = archive_links(&html)
        .into_iter()
        .map(|l| Entry { url: format!("https://365.rtvslo.si{l}"), id: path_parts(&format!("https://x{l}")).last().cloned(), ..Default::default() })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("RTV SLO: this show lists no recordings"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.to_string(),
        title: html_title(&html).or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| id.to_string()),
        extractor: "rtvslo.si:show".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(target("https://www.rtvslo.si/rtv365/arhiv/174842550?s=tv"), Some(Target::Recording("174842550".into())));
        assert_eq!(target("https://365.rtvslo.si/arhiv/utrip/174843754"), Some(Target::Recording("174843754".into())));
        assert_eq!(target("https://4d.rtvslo.si/arhiv/dnevnik/174842550"), Some(Target::Recording("174842550".into())));
        assert_eq!(target("https://365.rtvslo.si/oddaja/ekipa-bled/173250997"), Some(Target::Show("173250997".into())));
        assert_eq!(target("https://www.rtvslo.si/slovenija/novica/123"), None);
        assert_eq!(target("https://365.rtvslo.si/arhiv/utrip"), None);
    }

    #[test]
    fn media_formats() {
        let v: Value = serde_json::from_str(r#"{"mediaFiles":[{"bitrate":700000,"streams":{"hls_sec":"https://vodstr.rtvslo.si/a.mp4/playlist.m3u8"},"width":640,"height":360}],
            "addaptiveMedia":{"hls_sec":"https://vodstr.rtvslo.si/x.smil/playlist.m3u8"},
            "addaptiveMedia_sl":{"hls_sec":"https://vodstr.rtvslo.si/y.smil/playlist.m3u8"}}"#).unwrap();
        let f = formats(&v);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "sign-hls"]);
        let a: Value = serde_json::from_str(r#"{"mediaFiles":[{"mediaType":"MP3","bitrate":128000,"streams":{"https":"https://progressive.rtvslo.si/a/Ilgiorn2182101.mp3"},"filesize":21250944,"width":0,"height":0}]}"#).unwrap();
        let f = formats(&a);
        assert_eq!(f.len(), 1);
        assert!(f[0].is_audio_only());
        assert_eq!(f[0].tbr, Some(128.0));
        assert_eq!(f[0].height, None);
    }

    #[test]
    fn show_links() {
        let html = r#"<a class="x" href="/arhiv/ekipa-bled/1">a</a><a href="/arhiv/ekipa-bled/1">b</a><a href="/arhiv/ekipa-bled/2">"#;
        assert_eq!(archive_links(html), vec!["/arhiv/ekipa-bled/1", "/arhiv/ekipa-bled/2"]);
    }
}
