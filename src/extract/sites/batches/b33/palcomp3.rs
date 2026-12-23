//! Palco MP3 (`palcomp3.com.br/<artist>/<song>/`, `palcomp3.com/...`) through its GraphQL API: a song's HLS and MP3,
//! a song's video clip (`.../<song>/#clipe`, a YouTube video), and an artist's songs (`palcomp3.com.br/<artist>/`; each
//! entry is `<artist link>#dx-item=<music id>`, read back from the artist's list). The API sits behind Akamai, which
//! refuses some networks ("Access Denied"); that answers BLOCKED.

use crate::extract::util::{host, jnum, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const MUSIC_FIELDS: &str = "duration hls mp3File musicID plays title";

#[derive(Debug, PartialEq)]
enum Kind {
    Artist(String, Option<String>),
    Song(String, String),
    Video(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    if !matches!(host(url).as_str(), "palcomp3.com.br" | "palcomp3.com") {
        return None;
    }
    let (base, frag) = url.split_once('#').map(|(b, f)| (b, Some(f))).unwrap_or((url, None));
    let p = path_parts(base);
    let after_host = base.split_once("://").map(|(_, r)| r).unwrap_or(base);
    let slug_ok = |s: &str| !s.is_empty() && !s.contains(['?', '&']);
    match p.as_slice() {
        [a] if slug_ok(a) => Some(Kind::Artist(a.clone(), frag.and_then(|f| f.strip_prefix("dx-item=")).map(str::to_string))),
        [a, s, ..] if slug_ok(a) && slug_ok(s) => {
            // `/#clipe` right after the song (yt-dlp's PalcoMP3Video).
            let clip = frag == Some("clipe") && crate::extract::util::regex_cached(r"^[^/]+/[^/]+/[^/?&#]+/?$").map(|r| r.is_match(after_host)).unwrap_or(false);
            Some(if clip { Kind::Video(a.clone(), s.clone()) } else { Kind::Song(a.clone(), s.clone()) })
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn gql(http: &Http, artist: &str, fields: &str) -> Result<Value> {
    let q = format!("{{\n  artist(slug: \"{artist}\") {{\n    {fields}\n  }}\n}}");
    let u = format!("https://www.palcomp3.com.br/graphql/?query={}", crate::extract::util::enc(&q));
    match http.get_json(&u, &[]).await {
        Ok(v) => v["data"]["artist"].as_object().map(|_| v["data"]["artist"].clone()).ok_or_else(|| ExtractError::unavailable("Palco MP3: no such artist or song")),
        Err(e) if e.code == "HTTP_FORBIDDEN" => Err(ExtractError::blocked("palcomp3.com.br")),
        Err(e) => Err(e),
    }
}

fn music(m: &Value, page: &str) -> Option<Media> {
    let id = jstr(m, &["musicID"])?;
    let mut formats = Vec::new();
    if let Some(h) = jstr(m, &["hls"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &h));
    }
    if let Some(f) = jstr(m, &["mp3File"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::http("mp3", &f, "mp3").audio_only("mp3"));
    }
    Some(Media {
        id: id.clone(),
        title: jstr(m, &["title"]).unwrap_or(id),
        extractor: "PalcoMP3:song".into(),
        webpage_url: page.to_string(),
        duration: jnum(m, &["duration"]),
        view_count: jnum(m, &["plays"]).map(|n| n as u64),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Song(artist, song) => {
            let a = gql(http, &artist, &format!("music(slug: \"{song}\") {{\n      {MUSIC_FIELDS}\n    }}")).await?;
            let m = music(&a["music"], url).ok_or_else(|| ExtractError::unavailable("Palco MP3: no such song"))?;
            Ok(Extracted::Video(m))
        }
        Kind::Video(artist, song) => {
            let a = gql(http, &artist, &format!("music(slug: \"{song}\") {{\n      youtubeID\n    }}")).await?;
            let yt = jstr(&a, &["music", "youtubeID"]).ok_or_else(|| ExtractError::unavailable("Palco MP3: this song has no video clip"))?;
            Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={yt}") })
        }
        Kind::Artist(artist, item) => {
            let a = gql(http, &artist, &format!("artistID\n    musics {{\n      nodes {{\n        {MUSIC_FIELDS}\n      }}\n    }}\n    name")).await?;
            let page = format!("https://www.palcomp3.com.br/{artist}/");
            let nodes = a["musics"]["nodes"].as_array().cloned().unwrap_or_default();
            if let Some(want) = item {
                let n = nodes.iter().find(|n| jstr(n, &["musicID"]).as_deref() == Some(want.as_str())).ok_or_else(|| ExtractError::unavailable("Palco MP3: no such song"))?;
                return music(n, &page).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable("Palco MP3: no such song"));
            }
            let entries = nodes
                .iter()
                .filter_map(|n| {
                    let id = jstr(n, &["musicID"])?;
                    Some(Entry { url: format!("{page}#dx-item={id}"), id: Some(id), title: jstr(n, &["title"]), duration: jnum(n, &["duration"]), ..Default::default() })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&a, &["artistID"]).unwrap_or(artist.clone()),
                title: jstr(&a, &["name"]).unwrap_or(artist),
                extractor: "PalcoMP3:artist".into(),
                webpage_url: page,
                uploader: jstr(&a, &["name"]),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(kind("https://www.palcomp3.com.br/condedoforro/"), Some(Kind::Artist("condedoforro".into(), None)));
        assert_eq!(kind("https://www.palcomp3.com.br/condedoforro/#dx-item=42"), Some(Kind::Artist("condedoforro".into(), Some("42".into()))));
        assert_eq!(
            kind("https://www.palcomp3.com/maiaraemaraisaoficial/nossas-composicoes-cuida-bem-dela/"),
            Some(Kind::Song("maiaraemaraisaoficial".into(), "nossas-composicoes-cuida-bem-dela".into()))
        );
        assert_eq!(
            kind("https://www.palcomp3.com/maiaraemaraisaoficial/maiara-e-maraisa-voce-faz-falta-aqui-ao-vivo-em-vicosa-mg/#clipe"),
            Some(Kind::Video("maiaraemaraisaoficial".into(), "maiara-e-maraisa-voce-faz-falta-aqui-ao-vivo-em-vicosa-mg".into()))
        );
        assert!(!matches("https://www.palcomp3.com.br/"));
    }

    #[test]
    fn song() {
        let m = music(&json!({"musicID": 3162927, "title": "Nossas", "hls": "https://h/x.m3u8", "mp3File": "https://m/x.mp3", "duration": 210, "plays": 5}), "https://p").unwrap();
        assert_eq!(m.id, "3162927");
        assert_eq!(m.formats.len(), 2);
        assert!(m.formats[1].is_audio_only());
    }
}
