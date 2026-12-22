//! Viloud TV channels and their videos (`player.viloud.tv/embed/channel/<hash>`, `app.viloud.tv/player/embed/channel/
//! <hash>`, `.../channel/<hash>/video/<item hash>`): the channel service lists the channel's videos with their HLS
//! links. A channel is a playlist of its videos; a channel item link is that video. Live channels are not recorded.

use crate::extract::util::{enc, host, jnum, jstr, path_parts, unix_from_iso, unsmuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    parse_ref(url).is_some()
}

/// (channel hash, item hash).
fn parse_ref(url: &str) -> Option<(String, Option<String>)> {
    let h = host(url);
    if !(h == "viloud.tv" || h.ends_with(".viloud.tv")) || h == "services.viloud.tv" {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "channel")?;
    if !p[..i].iter().any(|s| s == "embed") {
        return None;
    }
    let is_hash = |s: &String| s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit());
    let ch = p.get(i + 1).filter(|s| is_hash(s))?.clone();
    let item = (p.get(i + 2).map(String::as_str) == Some("video")).then(|| p.get(i + 3).filter(|s| is_hash(s)).cloned()).flatten();
    Some((ch, item))
}

fn media_from(item: &Value, ch: &str) -> Option<Media> {
    let hls = jstr(item, &["content"]).or_else(|| jstr(item, &["s_reference"])).filter(|u| u.starts_with("http"))?;
    let id = jstr(item, &["s_hash"])?;
    let fmt = if hls.contains(".m3u8") {
        Format::hls("hls", &hls)
    } else {
        Format::http("http", &hls, crate::extract::util::url_ext(&hls).as_deref().unwrap_or("mp4"))
    };
    let thumb = jstr(item, &["s_thumbnail"]);
    let ts = jstr(item, &["created_at"]).and_then(|d| unix_from_iso(&d));
    Some(Media {
        id: id.clone(),
        title: jstr(item, &["s_name"]).unwrap_or_else(|| id.clone()),
        extractor: "viloud".into(),
        webpage_url: format!("https://player.viloud.tv/embed/channel/{ch}/video/{id}"),
        description: jstr(item, &["s_description"]).filter(|d| !d.is_empty()),
        duration: jnum(item, &["i_duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        tags: item["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats: vec![fmt],
        http_headers: [("Referer".to_string(), "https://player.viloud.tv/".to_string())].into(),
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(url);
    let (ch, item) = parse_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let referer = embedder.unwrap_or_else(|| url.clone());
    let api = format!("https://services.viloud.tv/channel/{ch}?ref={}", enc(&referer));
    let d = match http.get_json(&api, &[]).await {
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable("Viloud: no such channel")),
        other => other?,
    };
    let items: Vec<&Value> = d["content"].as_array().into_iter().flatten().collect();
    if let Some(want) = item {
        let it = items.iter().find(|i| jstr(i, &["s_hash"]).as_deref() == Some(&want)).ok_or_else(|| ExtractError::unavailable("Viloud: that video is no longer in the channel"))?;
        return media_from(it, &ch).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("Viloud: the video has no stream"));
    }
    let entries: Vec<Entry> = items
        .iter()
        .filter_map(|i| media_from(i, &ch))
        .map(|m| Entry { url: m.webpage_url, id: Some(m.id), title: Some(m.title), duration: m.duration, uploader: None })
        .collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("Viloud: this channel has no on-demand videos (a live channel?)"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: ch.clone(),
        title: jstr(&d, &["s_name"]).unwrap_or(ch),
        extractor: "viloud:channel".into(),
        webpage_url: url.clone(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refs_and_items() {
        let ch = "a6566a072624defcd7938ac96ed72c76";
        assert_eq!(parse_ref(&format!("https://app.viloud.tv/player/embed/channel/{ch}")), Some((ch.into(), None)));
        assert_eq!(
            parse_ref(&format!("https://player.viloud.tv/embed/channel/{ch}/video/82a2bf26cc8e75fdb9c6fa6681f316f4")),
            Some((ch.into(), Some("82a2bf26cc8e75fdb9c6fa6681f316f4".into())))
        );
        assert_eq!(parse_ref("https://viloud.tv/tv-broadcasting/"), None);
        let it = json!({"s_name":"Ink","s_hash":"82a2bf26cc8e75fdb9c6fa6681f316f4","i_duration":59,"created_at":"2023-05-05 16:02:35",
            "content":"https://vz-1.b-cdn.net/x/playlist.m3u8","s_thumbnail":"https://vz-1.b-cdn.net/x/thumbnail.jpg","tags":[]});
        let m = media_from(&it, ch).unwrap();
        assert_eq!((m.title.as_str(), m.duration, m.upload_date.as_deref()), ("Ink", Some(59.0), Some("20230505")));
        assert_eq!(m.formats[0].protocol, crate::extract::Protocol::M3u8);
    }
}
