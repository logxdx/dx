//! Acast podcasts through its feeder API: an episode (`shows.acast.com/<show>/episodes/<episode>`,
//! `www.acast.com/<show>/<episode>`, `embed.acast.com/<show>/<episode>`, `play.acast.com/s/<show>/<episode>`) and a
//! show's episodes as a list (`shows.acast.com/<show>`, `www.acast.com/<show>`, `play.acast.com/s/<show>`).

use super::common::clean_podcast_url;
use crate::extract::util::{date_from_unix, host, html_unescape, jnum, jstr, ju64, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use regex::Regex;
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Episode(String, String),
    Show(String),
}

/// First path segments of acast.com that are site pages, not shows.
const NOT_SHOWS: [&str; 14] =
    ["en", "sv", "de", "fr", "es", "no", "da", "about", "blog", "privacy", "advertisers", "podcasters", "careers", "s"];

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let rest: &[&str] = match h.as_str() {
        "play.acast.com" => p.strip_prefix(&["s"])?,
        "acast.com" | "shows.acast.com" | "embed.acast.com" => &p,
        _ => return None,
    };
    if h == "acast.com" && rest.first().is_some_and(|s| NOT_SHOWS.contains(s)) {
        return None;
    }
    match rest {
        [show, "episodes", ep] | [show, ep] if *ep != "episodes" => Some(Kind::Episode(show.to_string(), ep.to_string())),
        [show] if h != "embed.acast.com" => Some(Kind::Show(show.to_string())),
        _ => None,
    }
}

fn clean_html(s: &str) -> String {
    let br = Regex::new(r"(?i)<br\s*/?>|</p>").expect("br pattern");
    let tags = Regex::new(r"<[^>]+>").expect("tag pattern");
    let t = html_unescape(&tags.replace_all(&br.replace_all(s, "\n"), ""));
    t.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

fn episode(e: &Value, show: &Value, page: &str) -> Result<Media> {
    let src = jstr(e, &["url"]).ok_or_else(|| ExtractError::unavailable("Acast gave no audio for this episode"))?;
    let src = clean_podcast_url(&src);
    let ext = crate::extract::util::url_ext(&src).filter(|x| x.len() <= 4).unwrap_or_else(|| "mp3".into());
    let codec = match ext.as_str() {
        "m4a" | "aac" | "mp4" => "aac",
        "ogg" | "oga" => "vorbis",
        "opus" => "opus",
        _ => "mp3",
    };
    let mut f = Format::http(&ext, &src, &ext).audio_only(codec);
    f.filesize = ju64(e, &["contentLength"]);
    let ts = jstr(e, &["publishDate"]).and_then(|t| unix_from_iso(&t));
    let id = jstr(e, &["id"]).unwrap_or_default();
    Ok(Media {
        id: id.clone(),
        title: jstr(e, &["title"]).unwrap_or(id),
        extractor: "acast".into(),
        webpage_url: page.to_string(),
        description: jstr(e, &["description"]).or_else(|| jstr(e, &["summary"])).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        thumbnail: jstr(e, &["image"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(e, &["duration"]),
        uploader: jstr(show, &["author"]),
        playlist: jstr(show, &["title"]),
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let err = |e: ExtractError| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Acast: no such show or episode"),
        _ => e,
    };
    match k {
        Kind::Episode(show, ep) => {
            let api = format!("https://feeder.acast.com/api/v1/shows/{show}/episodes/{ep}?showInfo=true");
            let e = http.get_json(&api, &[]).await.map_err(err)?;
            let page = format!("https://shows.acast.com/{show}/episodes/{ep}");
            Ok(Extracted::Video(episode(&e, &e["show"], &page)?))
        }
        Kind::Show(show) => {
            let s = http.get_json(&format!("https://feeder.acast.com/api/v1/shows/{show}"), &[]).await.map_err(err)?;
            let entries = s["episodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    let id = jstr(e, &["id"])?;
                    Some(Entry {
                        url: format!("https://shows.acast.com/{show}/episodes/{id}"),
                        title: jstr(e, &["title"]),
                        duration: jnum(e, &["duration"]),
                        id: Some(id),
                        uploader: jstr(&s, &["author"]),
                    })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                id: jstr(&s, &["id"]).unwrap_or_else(|| show.clone()),
                title: jstr(&s, &["title"]).unwrap_or_else(|| show.clone()),
                extractor: "acast:channel".into(),
                webpage_url: format!("https://shows.acast.com/{show}"),
                uploader: jstr(&s, &["author"]),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(s: &str, e: &str) -> Option<Kind> {
        Some(Kind::Episode(s.into(), e.into()))
    }

    #[test]
    fn links() {
        assert_eq!(
            kind("https://shows.acast.com/sparpodcast/episodes/2.raggarmordet-rosterurdetforflutna"),
            ep("sparpodcast", "2.raggarmordet-rosterurdetforflutna")
        );
        assert_eq!(kind("http://embed.acast.com/adambuxton/ep.12-adam-joeschristmaspodcast2015"), ep("adambuxton", "ep.12-adam-joeschristmaspodcast2015"));
        assert_eq!(kind("https://play.acast.com/s/rattegangspodden/s04e09styckmordetihelenelund-del2-2"), ep("rattegangspodden", "s04e09styckmordetihelenelund-del2-2"));
        assert_eq!(kind("https://www.acast.com/sparpodcast/2.raggarmordet-rosterurdetforflutna"), ep("sparpodcast", "2.raggarmordet-rosterurdetforflutna"));
        assert_eq!(kind("https://www.acast.com/todayinfocus"), Some(Kind::Show("todayinfocus".into())));
        assert_eq!(kind("http://play.acast.com/s/ft-banking-weekly"), Some(Kind::Show("ft-banking-weekly".into())));
        assert_eq!(kind("https://shows.acast.com/sparpodcast"), Some(Kind::Show("sparpodcast".into())));
        assert_eq!(kind("https://www.acast.com/en/podcasters"), None);
        assert_eq!(kind("https://feeder.acast.com/api/v1/shows/x"), None);
    }

    #[test]
    fn parse() {
        let e = serde_json::json!({"id": "a1", "title": "T", "url": "https://flex.acast.com/audio.host/x.mp3",
            "contentLength": 10, "publishDate": "2023-05-23T07:19:22.000Z", "duration": 2618, "description": "<p>Hi<br>there</p>"});
        let m = episode(&e, &serde_json::json!({"title": "Show", "author": "A"}), "https://p").unwrap();
        assert_eq!(m.formats[0].url, "https://audio.host/x.mp3");
        assert!(m.formats[0].is_audio_only());
        assert_eq!(m.upload_date.as_deref(), Some("20230523"));
        assert_eq!(m.description.as_deref(), Some("Hi\nthere"));
    }
}
