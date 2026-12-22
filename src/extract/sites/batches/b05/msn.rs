//! MSN (`msn.com/<locale>/.../<slug>/vi-<id>` videos, `ar-<id>` articles): the content API's video files (MP4, HLS,
//! DASH) and captions; a third-party video (YouTube, Dailymotion, ...) and an article's social embeds go to their own
//! extractors.

use crate::extract::util::{date_from_unix, jnum, jstr, ju64, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

/// (locale, display id, page id).
fn ids(url: &str) -> Option<(String, String, String)> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    if !matches!(h.as_str(), "msn.com" | "www.msn.com" | "preview.msn.com") {
        return None;
    }
    let p = path_parts(url);
    if p.len() < 4 {
        return None;
    }
    let locale = &p[0];
    let lb = locale.as_bytes();
    if !(lb.len() == 5 && lb[2] == b'-' && locale.chars().filter(|c| *c != '-').all(|c| c.is_ascii_lowercase())) {
        return None;
    }
    let last = &p[p.len() - 1];
    let (kind, id) = last.split_once('-')?;
    // Content ids start with two capitals (`AA1zMcD7`, `BB1hz5Rj`), unlike `in-Seattle` style place slugs.
    let ok = kind.len() == 2
        && kind.chars().all(|c| c.is_ascii_lowercase())
        && id.len() >= 4
        && id.chars().all(|c| c.is_ascii_alphanumeric())
        && id.chars().take(2).all(|c| c.is_ascii_uppercase());
    ok.then(|| (locale.clone(), p[p.len() - 2].clone(), id.to_string()))
}

fn strip_tags(s: &str) -> String {
    let re = regex::Regex::new(r"(?s)<[^>]+>").unwrap();
    crate::extract::util::html_unescape(re.replace_all(s, " ").split_whitespace().collect::<Vec<_>>().join(" ").as_str())
}

fn formats_from(v: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for f in v["videoMetadata"]["externalVideoFiles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(f, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        let tag = jstr(f, &["format"]).map(|t| format!("-{t}")).unwrap_or_default();
        match url_ext(&u).as_deref() {
            Some("m3u8") => out.push(Format::hls(&format!("hls{tag}"), &u)),
            Some("mpd") => out.push(Format::dash(&format!("dash{tag}"), &u)),
            ext => {
                let mut fm = Format::http(&jstr(f, &["format"]).unwrap_or_else(|| format!("http-{}", out.len())), &u, ext.unwrap_or("mp4"));
                fm.filesize = ju64(f, &["fileSize"]);
                fm.width = ju64(f, &["width"]).map(|x| x as u32);
                fm.height = ju64(f, &["height"]).map(|x| x as u32);
                out.push(fm);
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (locale, display_id, page_id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let j = http.get_json(&format!("https://assets.msn.com/content/view/v2/Detail/{locale}/{page_id}"), &[]).await.map_err(|e| {
        if e.message.contains(" 410 ") || e.code == "NOT_FOUND" {
            ExtractError::unavailable("MSN: this content has expired or was removed")
        } else {
            e
        }
    })?;
    let title = jstr(&j, &["title"]).unwrap_or_else(|| display_id.clone());
    let source = jstr(&j, &["sourceHref"]).filter(|u| u.starts_with("http"));
    let ts = jstr(&j, &["createdDateTime"]).as_deref().and_then(unix_from_iso);
    let description = jstr(&j, &["abstract"]).or_else(|| jstr(&j, &["body"]).map(|b| strip_tags(&b))).filter(|d| !d.is_empty());
    match jstr(&j, &["type"]).as_deref() {
        Some("video") => {
            if j["thirdPartyVideoPlayer"]["enabled"].as_bool() == Some(true) {
                if let Some(s) = source {
                    return Ok(Extracted::Url { url: s });
                }
            }
            let formats = formats_from(&j);
            if formats.is_empty() {
                return Err(ExtractError::unavailable("MSN: this video has no playable files"));
            }
            let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
            for c in j["videoMetadata"]["closedCaptions"].as_array().into_iter().flatten() {
                let Some(h) = jstr(c, &["href"]).filter(|h| h.starts_with("http")) else { continue };
                let lang = jstr(c, &["locale"]).unwrap_or_else(|| "en-us".into());
                subtitles.entry(lang).or_default().push(Subtitle { url: h, ext: "ttml".into(), name: None });
            }
            Ok(Extracted::Video(Media {
                id: page_id,
                title,
                extractor: "msn".into(),
                webpage_url: url.to_string(),
                description,
                timestamp: ts,
                upload_date: ts.map(date_from_unix),
                thumbnail: jstr(&j, &["thumbnail", "image", "url"]),
                duration: jnum(&j, &["videoMetadata", "playTime"]),
                tags: j["keywords"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                uploader: jstr(&j, &["provider", "name"]),
                uploader_id: jstr(&j, &["provider", "id"]),
                formats,
                subtitles,
                ..Default::default()
            }))
        }
        Some("webcontent") => source.map(|url| Extracted::Url { url }).ok_or_else(|| ExtractError::parse("MSN: no source link for this web content")),
        Some("article") => {
            let entries: Vec<Entry> = j["socialEmbeds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| jstr(e, &["postUrl"]))
                .filter(|u| u.starts_with("http"))
                .map(|url| Entry { url, ..Default::default() })
                .collect();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("MSN: this article has no video"));
            }
            Ok(Extracted::Playlist(Playlist {
                id: page_id,
                title,
                extractor: "msn".into(),
                webpage_url: url.to_string(),
                uploader: jstr(&j, &["provider", "name"]),
                entries,
            }))
        }
        other => Err(ExtractError::unavailable(format!("MSN: unsupported page type {}", other.unwrap_or("(none)")))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_files() {
        assert_eq!(
            ids("https://www.msn.com/en-gb/video/news/president-macron-interrupts-trump-over-ukraine-funding/vi-AA1zMcD7"),
            Some(("en-gb".into(), "president-macron-interrupts-trump-over-ukraine-funding".into(), "AA1zMcD7".into()))
        );
        assert_eq!(ids("https://www.msn.com/en-gb/video/watch/films-success/vi-AA1znZGE?ocid=hpmsn").map(|i| i.2), Some("AA1znZGE".into()));
        assert_eq!(ids("https://www.msn.com/en-in/news/techandscience/watch-earth/ar-AA1zKoAc").map(|i| i.2), Some("AA1zKoAc".into()));
        assert_eq!(ids("https://www.msn.com/en-gb/video/webcontent/web-content/vi-AA1ybFaJ").map(|i| i.1), Some("web-content".into()));
        assert!(ids("https://www.msn.com/en-us/news").is_none());
        assert!(ids("https://www.msn.com/en-us/weather/forecast/in-Seattle").is_none());
        let v = json!({"videoMetadata":{"externalVideoFiles":[
            {"url":"https://p/a.m3u8","format":"1001"},{"url":"https://p/b.mp4","format":"105","height":1080,"width":1920,"fileSize":"123"},
            {"url":"https://p/c.mpd"}]}});
        let f = formats_from(&v);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls-1001", "105", "dash"]);
        assert_eq!((f[1].height, f[1].filesize), (Some(1080), Some(123)));
    }
}
