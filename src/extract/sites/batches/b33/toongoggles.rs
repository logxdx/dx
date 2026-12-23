//! ToonGoggles (`toongoggles.com/shows/<show id>[/<slug>/episodes/<episode id>]`): an episode, or every episode of a
//! show, from the site's API; the videos themselves play from Kaltura (partner 513551), which dx's Kaltura extractor
//! handles. (The API answered no episodes when this was ported.)

use crate::extract::util::{jstr, parse_duration};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;

const PARTNER: &str = "513551";

/// (show id, episode id).
fn parts(url: &str) -> Option<(String, Option<String>)> {
    let c = crate::extract::util::regex_cached(r"^https?://(?:www\.)?toongoggles\.com/shows/(\d+)(?:/[^/]+/episodes/(\d+))?").ok()?.captures(url)?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

async fn api(http: &Http, action: &str, query: &str) -> Result<Value> {
    http.get_json(&format!("https://api.toongoggles.com/{action}?{query}&for_ng=1&for_web=1&show_meta=1&version=7.0"), &[]).await
}

fn kaltura_url(ep: &Value) -> Option<String> {
    Some(crate::extract::sites::kaltura::canonical(PARTNER, &jstr(ep, &["entry_id"])?))
}

fn entry(ep: &Value) -> Option<Entry> {
    Some(Entry {
        url: kaltura_url(ep)?,
        id: jstr(ep, &["episode_id"]),
        title: jstr(ep, &["episode_name"]),
        duration: jstr(ep, &["hms"]).and_then(|d| parse_duration(&d)),
        uploader: None,
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (show, episode) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if let Some(ep) = episode {
        let d = api(http, "search", &format!("filter=episode&id={ep}")).await?;
        let first = d["objects"].get(0).ok_or_else(|| ExtractError::unavailable("ToonGoggles: no such episode"))?;
        let u = kaltura_url(first).ok_or_else(|| ExtractError::parse("ToonGoggles: episode without a Kaltura entry"))?;
        return Ok(Extracted::Url { url: u });
    }
    let d = api(http, "getepisodesbyshow", &format!("max=1000000000&showid={show}")).await?;
    let entries: Vec<Entry> = d["objects"].as_array().into_iter().flatten().filter_map(entry).collect();
    if entries.is_empty() {
        return Err(ExtractError::unavailable("ToonGoggles: this show has no episodes"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: show.clone(),
        title: jstr(&d, &["show_name"]).unwrap_or(show),
        extractor: "ToonGoggles".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(parts("http://www.toongoggles.com/shows/217143/bernard-season-2/episodes/217147/football"), Some(("217143".into(), Some("217147".into()))));
        assert_eq!(parts("http://www.toongoggles.com/shows/227759/om-nom-stories-around-the-world"), Some(("227759".into(), None)));
        assert!(!matches("http://www.toongoggles.com/movies/1"));
    }

    #[test]
    fn episodes() {
        let e = entry(&json!({"episode_id": "217147", "episode_name": "Football", "entry_id": "0_ziwdsdgc", "hms": "00:07:00"})).unwrap();
        assert_eq!(e.url, "https://www.kaltura.com/index.php/extwidget/preview/partner_id/513551/entry_id/0_ziwdsdgc");
        assert_eq!(e.duration, Some(420.0));
    }
}
