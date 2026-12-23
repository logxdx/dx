//! ART19 podcasts: an episode (`art19.com/shows/<show>/episodes/<uuid>`, `rss.art19.com/episodes/<uuid>.mp3`) and a
//! show's episodes as a list (`art19.com/shows/<show>`, `art19.com/shows/<show>/embed`, `rss.art19.com/<show>`).

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;

const ACCEPT: (&str, &str) = ("Accept", "application/vnd.art19.v0+json");

#[derive(Debug, PartialEq)]
enum Kind {
    Episode(String),
    Show(String),
}

fn is_uuid(s: &str) -> bool {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    hex.len() == 32 && hex.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)) && s.len() <= 36
}

fn is_slug(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

fn kind(url: &str) -> Option<Kind> {
    let h = host(url);
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match h.as_str() {
        "art19.com" => match p.as_slice() {
            ["shows", _, "episodes", ep, ..] if is_uuid(ep) => Some(Kind::Episode(ep.to_string())),
            ["shows", show] | ["shows", show, "embed"] if is_slug(show) => Some(Kind::Show(show.to_string())),
            _ => None,
        },
        "rss.art19.com" => match p.as_slice() {
            ["episodes", f] => f.strip_suffix(".mp3").filter(|id| is_uuid(id)).map(|id| Kind::Episode(id.to_string())),
            [show] if is_slug(show) && *show != "episodes" => Some(Kind::Show(show.to_string())),
            _ => None,
        },
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn media(id: &str, player: &Value, rss: &Value) -> Media {
    let mut formats = vec![Format::http("direct", &format!("https://rss.art19.com/episodes/{id}.mp3"), "mp3").audio_only("mp3")];
    if let Some(m) = rss["content"]["media"].as_object() {
        for (fid, d) in m {
            let Some(u) = jstr(d, &["url"]).filter(|u| u.starts_with("http")) else { continue };
            if fid == "waveform_bin" {
                continue;
            }
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| fid.clone());
            let mut f = Format::http(fid, &u, &ext).audio_only(match fid.as_str() {
                "ogg" => "vorbis",
                other => other,
            });
            f.preference = Some(if fid == "ogg" { -2 } else { -1 });
            formats.push(f);
        }
    }
    let e = &player["episode"];
    let c = &rss["content"];
    let ts = jstr(e, &["created_at"]).and_then(|t| unix_from_iso(&t));
    Media {
        id: id.to_string(),
        title: jstr(c, &["episode_title"]).or_else(|| jstr(e, &["title"])).unwrap_or_else(|| id.to_string()),
        extractor: "Art19".into(),
        webpage_url: jstr(c, &["episode_share_url"]).unwrap_or_else(|| format!("https://rss.art19.com/episodes/{id}.mp3")),
        description: jstr(c, &["episode_description_plain"]).or_else(|| jstr(e, &["description_plain"])),
        duration: jnum(c, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        playlist: jstr(c, &["series_title"]),
        playlist_id: jstr(c, &["series_id"]).or_else(|| jstr(e, &["series_id"])),
        uploader: jstr(c, &["series_title"]),
        thumbnail: jstr(c, &["cover_image"]),
        formats,
        ..Default::default()
    }
}

/// The episodes of a show's RSS feed, newest first as the feed lists them.
fn feed_entries(rss: &str) -> Vec<Entry> {
    let item = regex::Regex::new(r"(?s)<item>(.*?)</item>").expect("item pattern");
    let title = regex::Regex::new(r"(?s)<title>\s*(?:<!\[CDATA\[)?(.*?)(?:\]\]>)?\s*</title>").expect("title pattern");
    let enc = regex::Regex::new(r#"<enclosure[^>]+url="https://rss\.art19\.com/episodes/([0-9a-f-]{32,36})\.mp3"#).expect("enclosure pattern");
    item.captures_iter(rss)
        .filter_map(|c| {
            let body = &c[1];
            let id = enc.captures(body)?[1].to_string();
            Some(Entry {
                url: format!("https://rss.art19.com/episodes/{id}.mp3"),
                title: title.captures(body).map(|t| crate::extract::util::html_unescape(t[1].trim())),
                id: Some(id),
                ..Default::default()
            })
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Episode(id) => {
            let player = http.get_json(&format!("https://art19.com/episodes/{id}"), &[ACCEPT]).await;
            let rss = http.get_json(&format!("https://rss.art19.com/episodes/{id}.json"), &[]).await;
            if let (Err(e), Err(_)) = (&player, &rss) {
                return Err(match e.code {
                    "NOT_FOUND" => ExtractError::unavailable("ART19: no such episode"),
                    _ => e.clone(),
                });
            }
            Ok(Extracted::Video(media(&id, &player.unwrap_or(Value::Null), &rss.unwrap_or(Value::Null))))
        }
        Kind::Show(show) => {
            let d = http.get_json(&format!("https://art19.com/series/{show}"), &[ACCEPT]).await.map_err(|e| match e.code {
                "NOT_FOUND" => ExtractError::unavailable("ART19: no such show"),
                _ => e,
            })?;
            let s = &d["series"];
            let mut entries: Vec<Entry> = s["episode_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|id| Entry { url: format!("https://rss.art19.com/episodes/{id}.mp3"), id: Some(id.into()), ..Default::default() })
                .collect();
            let slug = jstr(s, &["slug"]).unwrap_or_else(|| show.clone());
            if entries.is_empty() {
                // The API stopped listing episodes for some shows; the show's RSS feed still does.
                if let Ok((_, rss)) = http.get_text(&format!("https://rss.art19.com/{slug}"), &[]).await {
                    entries = feed_entries(&rss);
                }
            }
            Ok(Extracted::Playlist(Playlist {
                id: jstr(s, &["id"]).unwrap_or_else(|| show.clone()),
                title: jstr(s, &["title"]).unwrap_or_else(|| slug.clone()),
                extractor: "Art19Show".into(),
                webpage_url: format!("https://art19.com/shows/{slug}"),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let ep = |s: &str| Some(Kind::Episode(s.into()));
        let show = |s: &str| Some(Kind::Show(s.into()));
        assert_eq!(kind("https://rss.art19.com/episodes/5ba1413c-48b8-472b-9cc3-cfd952340bdb.mp3"), ep("5ba1413c-48b8-472b-9cc3-cfd952340bdb"));
        assert_eq!(
            kind("https://art19.com/shows/scamfluencers/episodes/8319b776-4153-4d22-8630-631f204a03dd"),
            ep("8319b776-4153-4d22-8630-631f204a03dd")
        );
        assert_eq!(kind("https://www.art19.com/shows/5898c087-a14f-48dc-b6fc-a2280a1ff6e0/"), show("5898c087-a14f-48dc-b6fc-a2280a1ff6e0"));
        assert_eq!(kind("https://www.art19.com/shows/echt-gebeurd"), show("echt-gebeurd"));
        assert_eq!(kind("https://rss.art19.com/scamfluencers"), show("scamfluencers"));
        assert_eq!(kind("https://art19.com/shows/enthuellt/embed"), show("enthuellt"));
        assert_eq!(kind("https://art19.com/"), None);
        assert_eq!(kind("https://art19.com/shows/x/episodes/notauuid"), None);
    }

    #[test]
    fn feed() {
        let rss = r#"<rss><channel><title>Show</title><item><title><![CDATA[Ep &amp; 1]]></title>
            <enclosure url="https://rss.art19.com/episodes/c3f97fdd-0e36-495d-bc1b-407658d8f22a.mp3?rss_browser=x" type="audio/mpeg"/></item></channel></rss>"#;
        let e = feed_entries(rss);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].id.as_deref(), Some("c3f97fdd-0e36-495d-bc1b-407658d8f22a"));
        assert_eq!(e[0].title.as_deref(), Some("Ep & 1"));
    }

    #[test]
    fn parse() {
        let rss = serde_json::json!({"content": {"episode_title": "Why", "duration": 527.4, "series_title": "S",
            "media": {"waveform_bin": {"url": "https://c/x.dat"}, "mp3": {"url": "https://c/x.mp3"}, "ogg": {"url": "https://c/x.ogg"}}}});
        let player = serde_json::json!({"episode": {"created_at": "2024-01-22T16:26:55.057Z"}});
        let m = media("id1", &player, &rss);
        assert_eq!(m.title, "Why");
        assert_eq!(m.formats.len(), 3);
        assert_eq!(m.upload_date.as_deref(), Some("20240122"));
        assert!(m.formats.iter().all(|f| f.is_audio_only()));
    }
}
