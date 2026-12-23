//! Podchaser through its public API: an episode (`podchaser.com/podcasts/<show>-<id>/episodes/<ep>-<id>`) and a
//! podcast's episodes as a list (`podchaser.com/podcasts/<show>-<id>`, `.../episodes`).

use super::common::podcast_format;
use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Media, Playlist, Result};
use serde_json::{json, Value};

const PAGE: usize = 100;

/// The number after the last '-' of a `[\w-]+-\d+` slug.
fn trailing_id(slug: &str) -> Option<String> {
    let (head, id) = slug.rsplit_once('-')?;
    (!head.is_empty() && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

/// (podcast id, episode id).
fn ids(url: &str) -> Option<(String, Option<String>)> {
    if host(url) != "podchaser.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [s, pod, rest @ ..] if s == "podcasts" => {
            let pid = trailing_id(pod)?;
            match rest {
                [e, ep, ..] if e == "episodes" => Some((pid, Some(trailing_id(ep)?))),
                _ => Some((pid, None)),
            }
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn slug30(s: &str) -> String {
    s.chars().take(30).collect::<String>().trim_end_matches('-').to_string()
}

fn episode_url(e: &Value, podcast: &Value) -> Option<String> {
    let id = e["id"].as_u64()?;
    let pid = podcast["id"].as_u64()?;
    let ps = jstr(podcast, &["slug"]).unwrap_or_else(|| "podcast".into());
    let es = jstr(e, &["slug"]).unwrap_or_else(|| "episode".into());
    Some(format!("https://www.podchaser.com/podcasts/{}-{pid}/episodes/{}-{id}", slug30(&ps), slug30(&es)))
}

fn media(e: &Value, podcast: &Value, page: &str) -> Result<Media> {
    let id = e["id"].as_u64().map(|n| n.to_string()).ok_or_else(|| ExtractError::parse("Podchaser: no episode id"))?;
    let audio = jstr(e, &["audio_url"]).ok_or_else(|| ExtractError::unavailable("Podchaser gave no audio for this episode"))?;
    let ts = jstr(e, &["air_date"]).and_then(|d| crate::extract::util::unix_from_iso(&d));
    Ok(Media {
        title: jstr(e, &["title"]).unwrap_or_else(|| id.clone()),
        webpage_url: episode_url(e, podcast).unwrap_or_else(|| page.to_string()),
        id,
        extractor: "Podchaser".into(),
        description: jstr(e, &["description"]),
        duration: jnum(e, &["length"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        playlist: jstr(podcast, &["title"]),
        playlist_id: podcast["id"].as_u64().map(|n| n.to_string()),
        uploader: jstr(podcast, &["author"]).or_else(|| jstr(podcast, &["title"])),
        thumbnail: jstr(e, &["image_url"]),
        formats: vec![podcast_format("", &audio)],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (pid, eid) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let nf = |e: ExtractError| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Podchaser: no such podcast or episode"),
        _ => e,
    };
    let podcast = http.get_json(&format!("https://api.podchaser.com/podcasts/{pid}"), &[]).await.map_err(nf)?;
    if let Some(eid) = eid {
        let e = http.get_json(&format!("https://api.podchaser.com/podcasts/{pid}/episodes/{eid}/player_ids"), &[]).await.map_err(nf)?;
        return Ok(Extracted::Video(media(&e, &podcast, url)?));
    }
    let mut entries = Vec::new();
    for page in 0..200 {
        let body = json!({
            "start": page * PAGE, "count": PAGE, "sort_order": "SORT_ORDER_RECENT",
            "filters": {"podcast_id": pid}, "options": {},
        });
        let r = http.post_json("https://api.podchaser.com/list/episode", &body, &[]).await?;
        let list = r["entities"].as_array().cloned().unwrap_or_default();
        for e in &list {
            let Some(u) = episode_url(e, &podcast) else { continue };
            entries.push(Entry {
                url: u,
                id: e["id"].as_u64().map(|n| n.to_string()),
                title: jstr(e, &["title"]),
                duration: jnum(e, &["length"]),
                uploader: None,
            });
        }
        if list.len() < PAGE {
            break;
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: pid.clone(),
        title: jstr(&podcast, &["title"]).unwrap_or(pid),
        extractor: "Podchaser".into(),
        webpage_url: url.to_string(),
        uploader: jstr(&podcast, &["author"]),
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            ids("https://www.podchaser.com/podcasts/cum-town-36924/episodes/ep-285-freeze-me-off-104365585"),
            Some(("36924".into(), Some("104365585".into())))
        );
        assert_eq!(ids("https://www.podchaser.com/podcasts/the-bone-zone-28853"), Some(("28853".into(), None)));
        assert_eq!(ids("https://www.podchaser.com/podcasts/sean-carrolls-mindscape-scienc-699349/episodes"), Some(("699349".into(), None)));
        assert_eq!(ids("https://www.podchaser.com/podcasts"), None);
        assert_eq!(ids("https://www.podchaser.com/creators/x-1"), None);
    }

    #[test]
    fn parse() {
        let pod = json!({"id": 36924, "slug": "the-adam-friedland-show-podcast", "title": "S"});
        let e = json!({"id": 104365585, "slug": "ep-285-freeze-me-off", "title": "Ep. 285", "length": 3708,
            "air_date": "2021-11-10 08:00:59", "audio_url": "https://pscrb.fm/rss/p/traffic.megaphone.fm/IMP.mp3?u=1"});
        let m = media(&e, &pod, "https://p").unwrap();
        assert_eq!(m.upload_date.as_deref(), Some("20211110"));
        assert_eq!(m.formats[0].url, "https://traffic.megaphone.fm/IMP.mp3?u=1");
        assert_eq!(m.webpage_url, "https://www.podchaser.com/podcasts/the-adam-friedland-show-podcas-36924/episodes/ep-285-freeze-me-off-104365585");
    }
}
