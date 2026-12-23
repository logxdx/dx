//! This American Life episodes (`thisamericanlife.org/radio-archives/episode/<n>`, `thisamericanlife.org/<n>/<slug>`,
//! `thisamericanlife.org/play_full.php?play=<n>`): the page's `playlist-data` JSON names the MP3 and the HLS stream.

use crate::extract::util::{host, json_after, jstr, meta, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn episode(url: &str) -> Option<String> {
    if host(url) != "thisamericanlife.org" {
        return None;
    }
    let p = path_parts(url);
    let num = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match p.as_slice() {
        [a, b, n, ..] if a == "radio-archives" && b == "episode" && num(n) => Some(n.clone()),
        [f] if f == "play_full.php" => query_param(url, "play").filter(|n| num(n)),
        // The site's current episode links: `/<n>/<slug>`.
        [n, _slug] if num(n) => Some(n.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    episode(url).is_some()
}

fn media(page: &str, id: &str) -> Result<Media> {
    let data = page.find(r#"<script id="playlist-data""#).and_then(|i| json_after(&page[i..], ">")).unwrap_or(Value::Null);
    let title = jstr(&data, &["title"])
        .or_else(|| meta(page, &["twitter:title"]))
        .ok_or_else(|| ExtractError::parse("This American Life: no title on the episode page"))?;
    let mut formats = Vec::new();
    if let Some(a) = jstr(&data, &["audio"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::http("mp3", &a, "mp3").audio_only("mp3"));
    }
    let stream = jstr(&data, &["stream"]).unwrap_or_else(|| format!("https://stream.thisamericanlife.org/{id}/stream/{id}_64k.m3u8"));
    let mut h = Format::hls("hls-64", &stream).audio_only("aac");
    h.ext = "m4a".into();
    h.abr = Some(64.0);
    h.tbr = Some(64.0);
    // A media playlist (no variants to read), so give it its details here; the MP3 comes first when there is one.
    h.preference = Some(-1);
    formats.push(h);
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "ThisAmericanLife".into(),
        webpage_url: format!("https://www.thisamericanlife.org/{id}"),
        description: meta(page, &["description", "og:description"]),
        thumbnail: meta(page, &["og:image", "twitter:image"]),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = episode(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http
        .get_text(&format!("https://www.thisamericanlife.org/radio-archives/episode/{id}"), &[])
        .await
        .map_err(|e| match e.code {
            "NOT_FOUND" => ExtractError::unavailable("This American Life: no such episode"),
            _ => e,
        })?;
    Ok(Extracted::Video(media(&page, &id)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(episode("http://www.thisamericanlife.org/radio-archives/episode/487/harper-high-school-part-one").as_deref(), Some("487"));
        assert_eq!(episode("http://www.thisamericanlife.org/play_full.php?play=487").as_deref(), Some("487"));
        assert_eq!(episode("https://www.thisamericanlife.org/487/harper-high-school-part-one").as_deref(), Some("487"));
        assert_eq!(episode("https://www.thisamericanlife.org/about"), None);
    }

    #[test]
    fn page() {
        let p = r#"<meta name="description" content="Five months." /><script id="playlist-data" type="application/json">{"audio":"https:\/\/www.thisamericanlife.org\/a\/487.mp3","title":"487: Harper High School - Part One","stream":"https:\/\/stream.thisamericanlife.org\/487\/487_64k.m3u8"}</script>"#;
        let m = media(p, "487").unwrap();
        assert_eq!(m.title, "487: Harper High School - Part One");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].url, "https://stream.thisamericanlife.org/487/487_64k.m3u8");
        assert_eq!(m.description.as_deref(), Some("Five months."));
    }
}
