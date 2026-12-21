//! Vidyard (`play.vidyard.com/<uuid>`, `share.vidyard.com/watch/<uuid>`, `<hub>.vidyard.com/watch/<uuid>`,
//! `embed.vidyard.com/share/<uuid>`) through the player's JSON: HLS and MP4 sources and captions. A player with
//! several chapters is a playlist. Pages with a Vidyard embed are sent here by the generic extractor.

use crate::extract::util::{host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Entry, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    uuid(url).is_some()
}

fn uuid(url: &str) -> Option<String> {
    let h = host(url);
    if !(h == "vidyard.com" || h.ends_with(".vidyard.com")) {
        return None;
    }
    let p = path_parts(url);
    let raw = match (h.as_str(), p.iter().map(String::as_str).collect::<Vec<_>>().as_slice()) {
        ("play.vidyard.com", ["player", id, ..]) => id.to_string(),
        ("play.vidyard.com", [id, ..]) => id.to_string(),
        ("embed.vidyard.com", ["share", id, ..]) => id.to_string(),
        (_, ["watch", id, ..]) => id.to_string(),
        _ => return None,
    };
    let id = raw.split('.').next().unwrap_or("").to_string();
    (id.len() >= 16 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).then_some(id)
}

fn media_from(ch: &Value) -> Option<Media> {
    let id = jstr(ch, &["facadeUuid"])?;
    let mut formats = Vec::new();
    let sources = &ch["sources"];
    // `hls` lists an `auto` master and the single renditions; the master holds them all.
    let hls: Vec<&Value> = sources["hls"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    if let Some(auto) = hls.iter().find(|s| jstr(s, &["profile"]).as_deref() == Some("auto")).and_then(|s| jstr(s, &["url"])) {
        formats.push(Format::hls("hls", &auto));
    } else {
        for (i, s) in hls.iter().enumerate() {
            if let Some(u) = jstr(s, &["url"]) {
                formats.push(Format::hls(&format!("hls-{i}"), &u));
            }
        }
    }
    for (kind, list) in sources.as_object().into_iter().flatten() {
        if kind == "hls" {
            continue;
        }
        for s in list.as_array().into_iter().flatten() {
            let Some(u) = jstr(s, &["url"]) else { continue };
            let profile = jstr(s, &["profile"]).unwrap_or_default();
            let ext = jstr(s, &["mimeType"]).and_then(|m| crate::extract::util::mime_ext(&m).map(str::to_string)).unwrap_or_else(|| kind.clone());
            let mut f = Format::http(&format!("http-{kind}-{profile}"), &u, &ext);
            f.height = profile.strip_suffix('p').and_then(|p| p.parse().ok());
            if formats.iter().any(|x: &Format| x.format_id == f.format_id) {
                f.format_id = format!("{}-{}", f.format_id, formats.len());
            }
            formats.push(f);
        }
    }
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for c in ch["captions"].as_array().into_iter().flatten() {
        let Some(u) = jstr(c, &["vttUrl"]) else { continue };
        let lang = jstr(c, &["language"]).unwrap_or_else(|| "und".into());
        subtitles.entry(lang).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: jstr(c, &["name"]) });
    }
    let thumbs: Vec<Thumbnail> = ["small", "normal"]
        .iter()
        .filter_map(|k| jstr(ch, &["thumbnailUrls", k]))
        .map(|url| Thumbnail { url, width: None, height: None })
        .collect();
    Some(Media {
        id: id.clone(),
        title: jstr(ch, &["name"]).unwrap_or_else(|| id.clone()),
        extractor: "vidyard".into(),
        webpage_url: format!("https://play.vidyard.com/{id}"),
        description: jstr(ch, &["description"]).map(|d| crate::extract::util::html_unescape(&d)).filter(|d| !d.trim().is_empty()),
        duration: jnum(ch, &["milliseconds"]).map(|m| m / 1000.0).or_else(|| jnum(ch, &["seconds"])),
        tags: ch["tags"].as_array().map(|a| a.iter().filter_map(|t| jstr(t, &["name"])).collect()).unwrap_or_default(),
        thumbnail: thumbs.last().map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        subtitles,
        http_headers: [("Referer".to_string(), "https://play.vidyard.com/".to_string())].into(),
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = uuid(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://play.vidyard.com/player/{id}.json"), &[]).await?;
    let chapters = d.pointer("/payload/chapters").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut items: Vec<Media> = chapters.iter().filter_map(media_from).filter(|m| !m.formats.is_empty()).collect();
    match items.len() {
        0 => Err(ExtractError::unavailable("Vidyard has no playable source for this video")),
        1 => Ok(Extracted::Video(items.remove(0))),
        _ => Ok(Extracted::Playlist(Playlist {
            id: jstr(&d, &["payload", "playerUuid"]).unwrap_or(id.clone()),
            title: jstr(&d, &["payload", "name"]).unwrap_or(id),
            extractor: "vidyard".into(),
            webpage_url: url.to_string(),
            uploader: None,
            entries: items
                .into_iter()
                .map(|m| Entry { url: m.webpage_url, id: Some(m.id), title: Some(m.title), duration: m.duration, uploader: None })
                .collect(),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_chapters() {
        assert_eq!(uuid("https://play.vidyard.com/iDqTwWGrd36vaLuaCY3nTs.html").as_deref(), Some("iDqTwWGrd36vaLuaCY3nTs"));
        assert_eq!(uuid("https://play.vidyard.com/player/7GAApnNNbcZZ46k6JqJQSh.json?x=0").as_deref(), Some("7GAApnNNbcZZ46k6JqJQSh"));
        assert_eq!(uuid("https://vyexample03.hubs.vidyard.com/watch/oTDMPlUv--51Th455G5u7Q").as_deref(), Some("oTDMPlUv--51Th455G5u7Q"));
        assert_eq!(uuid("https://embed.vidyard.com/share/SyStyHtYujcBHe5PkZc5DL").as_deref(), Some("SyStyHtYujcBHe5PkZc5DL"));
        assert_eq!(uuid("https://www.vidyard.com/pricing/"), None);
        let ch = serde_json::json!({"facadeUuid":"abcdefghijklmnop","name":"Demo","seconds":99,
            "sources":{"hls":[{"profile":"auto","url":"https://c/a.m3u8"},{"profile":"720p","url":"https://c/720.m3u8"}],
                       "mp4":[{"profile":"720p","url":"https://c/hd.mp4","mimeType":"video/mp4"}]},
            "captions":[{"vttUrl":"https://c/en.vtt","language":"en","name":"English"}]});
        let m = media_from(&ch).unwrap();
        assert_eq!(m.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "http-mp4-720p"]);
        assert_eq!(m.formats[1].height, Some(720));
        assert_eq!(m.duration, Some(99.0));
    }
}
