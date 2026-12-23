//! DVTV on Aktuálně.cz: a video (`video.aktualne.cz/.../r~<32 hex>/`) from its BBX player setup, or the videos of a
//! page that lists several (`playlist.push({...})`) as `<page>#dx-item=<n>` entries.

use super::common::{item_link, search_all, split_item};
use super::js::js_to_json;
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, json_at, meta, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    crate::extract::util::regex_cached(r"^https?://video\.aktualne\.cz/(?:[^/]+/)+r~([0-9a-f]{32})").ok()?.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url.split('#').next().unwrap_or(url)).is_some()
}

fn parse_js(js: &str) -> Option<Value> {
    serde_json::from_str(js.trim()).ok().or_else(|| serde_json::from_str(&js_to_json(js)).ok())
}

fn media_of(data: &Value, id: &str, ts: Option<i64>, url: &str) -> Media {
    let mut data = data.clone();
    if let Some(ls) = data["plugins"]["liveStarter"].as_object().cloned() {
        for (k, v) in ls {
            data[k] = v;
        }
    }
    let mut formats = Vec::new();
    if let Some(tracks) = data["tracks"].as_object() {
        for list in tracks.values() {
            for v in list.as_array().into_iter().flatten() {
                let Some(src) = jstr(v, &["src"]) else { continue };
                let ty = jstr(v, &["type"]).unwrap_or_default();
                if ty == "application/vnd.apple.mpegurl" || src.contains(".m3u8") {
                    formats.push(Format::hls("hls", &src));
                } else if ty == "application/dash+xml" || src.contains(".mpd") {
                    formats.push(Format::dash("dash", &src));
                } else {
                    let ext = crate::extract::util::url_ext(&src).or_else(|| crate::extract::util::mime_ext(&ty).map(str::to_string)).unwrap_or_else(|| "mp4".into());
                    let label = jstr(v, &["label"]);
                    let id = ["http".to_string(), ext.clone()].into_iter().chain(label.clone()).collect::<Vec<_>>().join("-");
                    let mut f = Format::http(&id, &src, &ext);
                    f.height = label.and_then(|l| l.trim_end_matches(['p', 'P']).parse().ok());
                    formats.push(f);
                }
            }
        }
    }
    super::common::unique_ids(&mut formats);
    Media {
        id: jstr(&data, &["mediaid"]).unwrap_or_else(|| id.to_string()),
        title: jstr(&data, &["title"]).map(|t| html_unescape(&t)).unwrap_or_else(|| id.to_string()),
        extractor: "dvtv".into(),
        webpage_url: url.into(),
        description: jstr(&data, &["description"]),
        thumbnail: jstr(&data, &["image"]),
        duration: jnum(&data, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: data["plugins"]["liveStarter"].is_object().then_some(true),
        formats,
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, item) = split_item(url);
    let id = video_id(&page_url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(&page_url, &[]).await?;
    let ts = meta(&page, &["article:published_time"]).and_then(|t| unix_from_iso(&t));
    let items = search_all(&page, r"(?s)playlist\.push\((\{.+?\})\);");
    if !items.is_empty() {
        let medias: Vec<Media> = items.iter().filter_map(|i| parse_js(i)).map(|d| media_of(&d, &id, ts, &page_url)).collect();
        if let Some(item) = item {
            let m = item.parse::<usize>().ok().and_then(|n| medias.into_iter().nth(n)).ok_or_else(|| ExtractError::unavailable("DVTV: video not on this page"))?;
            return Ok(Extracted::Video(m));
        }
        return Ok(Extracted::Playlist(Playlist {
            id: id.clone(),
            title: meta(&page, &["twitter:title"]).unwrap_or(id),
            extractor: "dvtv".into(),
            webpage_url: page_url.clone(),
            uploader: None,
            entries: medias
                .iter()
                .enumerate()
                .map(|(n, m)| Entry { url: item_link(&page_url, &n.to_string()), id: Some(m.id.clone()), title: Some(m.title.clone()), duration: m.duration, uploader: None })
                .collect(),
        }));
    }
    let start = page.find("BBXPlayer.setup(").ok_or_else(|| ExtractError::unavailable("DVTV: no video on this page"))?;
    let data = json_at(&page, start + "BBXPlayer.setup".len())
        .or_else(|| {
            let raw = crate::extract::util::regex_cached(r"(?s)BBXPlayer\.setup\((.+?)\);").ok()?.captures(&page[start..])?[1].to_string();
            // Function calls around values (`htmldeentitize("...")`) are dropped.
            let raw = crate::extract::util::regex_cached(r"\w+?\((.+)\)").ok()?.replace_all(&raw, "$1").into_owned();
            parse_js(&raw)
        })
        .ok_or_else(|| ExtractError::parse("DVTV: unreadable player setup"))?;
    let m = media_of(&data, &id, ts, &page_url);
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("DVTV: no streams for this video"));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_setup() {
        assert_eq!(
            video_id("http://video.aktualne.cz/dvtv/vondra-o-ceskem/r~e5efe9ca855511e4833a0025900fea04/").as_deref(),
            Some("e5efe9ca855511e4833a0025900fea04")
        );
        assert!(matches("http://video.aktualne.cz/v-cechach-poprve/r~45b4b00483ec11e4883b002590604f2e/"));
        assert!(!matches("https://video.aktualne.cz/dvtv/"));
        let d = parse_js(r#"{title: 'A &amp; B', mediaid: 'm1', tracks: {MP4: [{src: 'https://x/a_720.mp4', type: 'video/mp4', label: '720p'}], HLS: []}}"#).unwrap();
        let m = media_of(&d, "x", None, "https://p");
        assert_eq!(m.title, "A & B");
        assert_eq!(m.id, "m1");
        assert_eq!(m.formats[0].format_id, "http-mp4-720p");
        assert_eq!(m.formats[0].height, Some(720));
    }
}
