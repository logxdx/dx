//! The TV 2 regional stations (TV SYD, TV2 ØSTJYLLAND, TV MIDTVEST, TV2 Fyn, TV2 East, TV2 Lorry, TV2 Nord, TV2
//! Kosmopol): an article's JW Player videos (the `x-data="video_player({...})"` players) as a playlist of JW Player
//! media; and TV2 Bornholm's play site (`play.tv2bornholm.dk/?...id=<n>`) through its AJAX endpoint. The stations
//! serve only Danish networks (an empty 406 elsewhere), answered with GEO_BLOCKED.

use super::common::{js_to_json, rx};
use crate::extract::util::{html_unescape, jstr, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::{json, Value};

#[derive(Debug, PartialEq)]
enum Kind {
    Article(String),
    Bornholm(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = rx(r"^https?://play\.tv2bornholm\.dk/\?.*?\bid=(\d+)").captures(url) {
        return Some(Kind::Bornholm(c[1].to_string()));
    }
    let c = rx(r"^https?://(?:www\.)?(?:tvsyd|tv2ostjylland|tvmidtvest|tv2fyn|tv2east|tv2lorry|tv2nord|tv2kosmopol)\.dk/(?:[^/?#]+/)*([^/?#&]+)").captures(url)?;
    Some(Kind::Article(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn geo(e: ExtractError) -> ExtractError {
    if e.code == "HTTP_STATUS" && e.message.contains("406") {
        ExtractError::new("GEO_BLOCKED", "TV 2: this station's site only answers Danish networks (try --proxy)")
    } else {
        e
    }
}

/// The JW Player media ids of the article's players (`jwpMediaId` or `videoId`).
fn player_ids(page: &str) -> Vec<String> {
    let space = rx(r"(?is)<article\b.*?</article>").find(page).map(|m| m.as_str()).unwrap_or(page);
    let mut out = Vec::new();
    for c in rx(r#"x-data="(?:video_player|simple_player)\((\{[^"]+\})"#).captures_iter(space) {
        let Ok(v) = serde_json::from_str::<Value>(&js_to_json(&html_unescape(&c[1]))) else { continue };
        for k in ["jwpMediaId", "videoId"] {
            if let Some(id) = v[k].as_str().filter(|s| !s.is_empty()) {
                out.push(id.to_string());
            }
        }
    }
    out
}

/// Bornholm's flowplayer setup: its title and source links.
fn bornholm_media(d: &str, id: &str, url: &str) -> Result<Media> {
    let title = super::common::search(d, &[r#"title\s*:\s*"([^"]+)""#, r"title\s*:\s*'([^']+)'"]).unwrap_or_else(|| id.to_string());
    let sources = super::common::search(d, &[r"(?s)sources:\s*(\[.+?\]),"])
        .and_then(|s| serde_json::from_str::<Value>(&js_to_json(&s)).ok())
        .unwrap_or_default();
    let mut formats: Vec<Format> = Vec::new();
    for s in sources.as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        if formats.iter().any(|f| f.url == src) {
            continue;
        }
        let ty = jstr(s, &["type"]).unwrap_or_default();
        let ext = url_ext(&src).unwrap_or_default();
        formats.push(if ty == "application/x-mpegurl" || ext == "m3u8" {
            Format::hls("hls", &src)
        } else if ty == "application/dash+xml" || ext == "mpd" {
            Format::dash("dash", &src)
        } else {
            Format::http(if ext.is_empty() { "mp4" } else { &ext }, &src, if ext.is_empty() { "mp4" } else { &ext })
        });
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TV2 Bornholm: no video for this id"));
    }
    Ok(Media { id: id.into(), title, extractor: "TV2DKBornholmPlay".into(), webpage_url: url.into(), formats, ..Default::default() })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Article(id) => {
            let (_, page) = http.get_text(url, &[]).await.map_err(geo)?;
            let entries = player_ids(&page)
                .into_iter()
                .map(|v| Entry { url: format!("https://cdn.jwplayer.com/v2/media/{v}"), id: Some(v), ..Default::default() })
                .collect::<Vec<_>>();
            if entries.is_empty() {
                return Err(ExtractError::unavailable("TV 2: no video in this article"));
            }
            Ok(Extracted::Playlist(Playlist { id: id.clone(), title: id, extractor: "TV2DK".into(), webpage_url: url.into(), uploader: None, entries }))
        }
        Kind::Bornholm(id) => {
            let r = http
                .post_json(
                    "https://play.tv2bornholm.dk/controls/AJAX.aspx/specifikVideo",
                    &json!({"playlist_id": id, "serienavn": ""}),
                    &[("X-Requested-With", "XMLHttpRequest")],
                )
                .await
                .map_err(geo)?;
            let d = jstr(&r, &["d"]).ok_or_else(|| ExtractError::unavailable("TV2 Bornholm: no video for this id"))?;
            Ok(Extracted::Video(bornholm_media(&d, &id, url)?))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_players() {
        assert_eq!(kind("https://www.tvsyd.dk/nyheder/28-10-2019/1930/1930-28-okt-2019?autoplay=1#player"), Some(Kind::Article("1930-28-okt-2019".into())));
        assert_eq!(kind("https://www.tv2kosmopol.dk/metropolen/chaufforer-beordres"), Some(Kind::Article("chaufforer-beordres".into())));
        assert_eq!(kind("http://play.tv2bornholm.dk/?area=specifikTV&id=781021"), Some(Kind::Bornholm("781021".into())));
        assert!(kind("https://www.tv2.dk/nyheder/x").is_none());
        let p = r#"<header x-data="video_player({jwpMediaId: 'zzz'})"></header><article><div x-data="video_player({&quot;jwpMediaId&quot;:&quot;sPp5z21q&quot;})"></div>
            <div x-data="simple_player({videoId: 'oD9cyq0m', autoplay: false})"></div></article>"#;
        assert_eq!(player_ids(p), vec!["sPp5z21q".to_string(), "oD9cyq0m".to_string()]);
        let d = r#"flowplayer({ title: "12Nyheder-27.11.19", sources: [{type: "application/x-mpegurl", src: "https://x/a.m3u8"}, {src: "https://x/a.m3u8"}], })"#;
        let m = bornholm_media(d, "781021", "u").unwrap();
        assert_eq!(m.title, "12Nyheder-27.11.19");
        assert_eq!(m.formats.len(), 1);
    }
}
