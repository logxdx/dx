//! Spreaker: episodes (`spreaker.com/episode/<slug>--<id>`, `api.spreaker.com/episode/<id>`) through the v2 API, and
//! shows (`spreaker.com/podcast/<slug>--<id>`, `spreaker.com/show/<id>`) as their RSS feed.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    matches!(host(url).as_str(), "spreaker.com" | "api.spreaker.com") && ids(url).is_some()
}

fn trailing_digits(s: &str) -> Option<String> {
    let rev: String = s.chars().rev().take_while(char::is_ascii_digit).collect();
    let d: String = rev.chars().rev().collect();
    (!d.is_empty()).then_some(d)
}

/// ("episode" | "show", id).
fn ids(url: &str) -> Option<(&'static str, String)> {
    let p = path_parts(url);
    let api = host(url) == "api.spreaker.com";
    match (p.first()?.as_str(), p.get(1)) {
        ("episode" | "episodes", Some(s)) => Some(("episode", trailing_digits(s)?)),
        ("download", Some(e)) if api && e == "episode" => Some(("episode", trailing_digits(p.get(2)?)?)),
        ("v2", Some(e)) if api && e == "episodes" => Some(("episode", trailing_digits(p.get(2)?)?)),
        ("podcast", Some(s)) if s.contains("--") => Some(("show", trailing_digits(s)?)),
        ("show", Some(s)) => Some(("show", trailing_digits(s)?)),
        _ => None,
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, id) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == "show" {
        let feed_url = format!("https://www.spreaker.com/show/{id}/episodes/feed");
        let feed = super::feed::fetch(http, &feed_url).await?;
        let mut pl = super::feed::playlist(&feed_url, &feed, "spreaker:show");
        pl.id = id;
        return Ok(Extracted::Playlist(pl));
    }
    let key = query_param(url, "key").map(|k| format!("?key={}", crate::extract::util::enc(&k))).unwrap_or_default();
    let (status, d) = http.get_json_status(&format!("https://api.spreaker.com/v2/episodes/{id}{key}"), &[]).await?;
    let e = &d["response"]["episode"];
    if status >= 400 || !e.is_object() {
        return Err(ExtractError::unavailable(format!("Spreaker: episode {id} not found")));
    }
    let link = jstr(e, &["download_url"])
        .filter(|_| e["download_enabled"].as_bool() != Some(false))
        .or_else(|| jstr(e, &["playback_url"]))
        .ok_or_else(|| ExtractError::unavailable("Spreaker: no audio for this episode"))?;
    // "2017-08-09 03:45:36" is UTC.
    let ts = jstr(e, &["published_at"]).and_then(|t| unix_from_iso(&format!("{}Z", t.replace(' ', "T"))));
    Ok(Extracted::Video(Media {
        id,
        title: jstr(e, &["title"]).unwrap_or_else(|| "episode".into()),
        extractor: "spreaker".into(),
        webpage_url: jstr(e, &["site_url"]).unwrap_or_else(|| url.to_string()),
        description: jstr(e, &["description"]),
        duration: jnum(e, &["duration"]).or_else(|| jnum(e, &["length"])).map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(e, &["author", "fullname"]),
        uploader_id: jstr(e, &["author_id"]),
        channel: jstr(e, &["show", "title"]),
        channel_id: jstr(e, &["show_id"]),
        view_count: ju64(e, &["plays_count"]),
        like_count: ju64(e, &["likes_count"]),
        age_limit: e["explicit"].as_bool().map(|x| if x { 18 } else { 0 }),
        thumbnail: jstr(e, &["image_original_url"]).or_else(|| jstr(e, &["image_url"])),
        formats: vec![Format::http("mp3", &link, "mp3").audio_only("mp3")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::ids;

    #[test]
    fn links() {
        assert_eq!(ids("https://api.spreaker.com/episode/12534508"), Some(("episode", "12534508".into())));
        assert_eq!(ids("https://api.spreaker.com/download/episode/12534508/swm_ep15.mp3"), Some(("episode", "12534508".into())));
        assert_eq!(ids("https://www.spreaker.com/episode/ep-15-music-marketing-likes-part-2--12534508"), Some(("episode", "12534508".into())));
        assert_eq!(ids("https://www.spreaker.com/podcast/health-wealth--5918323"), Some(("show", "5918323".into())));
        assert_eq!(ids("https://www.spreaker.com/show/5887186/episodes/feed"), Some(("show", "5887186".into())));
        assert_eq!(ids("https://www.spreaker.com/explore"), None);
    }
}
