//! Podbay (`podbay.fm/p/<show>/e/<timestamp>` episodes, `podbay.fm/p/<show>` shows). Pages are asked for as
//! `dx/<version>` (the site's bot check refuses browser User-Agents from non-browser clients). An episode comes from the
//! page's Next.js data, its enclosure link freed of tracking prefixes. A show is its podcast feed (read by dx's feed
//! reader, every episode); the episodes listed on the page are the fallback (yt-dlp's show API is retired).

use super::common::{clean_html, next_data, podcast_format, re};
use crate::extract::sites::feed;
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

/// (show slug, episode timestamp).
fn parts(url: &str) -> Option<(String, Option<String>)> {
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    static SHOW: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&EP, r"^https?://podbay\.fm/p/([^/?#]+)/e/(\d+)").captures(url) {
        return Some((c[1].to_string(), Some(c[2].to_string())));
    }
    re(&SHOW, r"^https?://podbay\.fm/p/([^/?#]+)/?(?:$|[?#])").captures(url).map(|c| (c[1].to_string(), None))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn episode(e: &Value, show: &str, url: &str) -> Result<Media> {
    let audio = jstr(e, &["mediaURL"]).or_else(|| jstr(e, &["enclosureUrl"])).ok_or_else(|| ExtractError::unavailable("Podbay: this episode has no audio"))?;
    let id = jstr(e, &["_id"]).or_else(|| jstr(e, &["id"])).unwrap_or_else(|| show.to_string());
    let ts = jnum(e, &["timestamp"]).map(|t| t as i64);
    Ok(Media {
        title: jstr(e, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "PodbayFM".into(),
        webpage_url: url.to_string(),
        description: jstr(e, &["description"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        duration: jnum(e, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(e, &["podcast", "title"]),
        uploader: jstr(e, &["podcast", "author"]),
        formats: vec![podcast_format("", &audio)],
        ..Default::default()
    })
}

async fn page(http: &Http, url: &str) -> Result<Value> {
    let (_, html) = http.get_text(url, &[("User-Agent", UA)]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Podbay: no such show or episode"),
        "HTTP_FORBIDDEN" => ExtractError::blocked("podbay.fm"),
        _ => e,
    })?;
    if html.contains("challenges.cloudflare.com") && !html.contains("__NEXT_DATA__") {
        return Err(ExtractError::blocked("podbay.fm"));
    }
    next_data(&html).map(|d| d["props"]["pageProps"].clone()).ok_or_else(|| ExtractError::parse("Podbay: no page data"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (show, ep) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if ep.is_some() {
        let p = page(http, url).await?;
        return Ok(Extracted::Video(episode(&p["episode"], &show, url)?));
    }
    let p = page(http, &format!("https://podbay.fm/p/{show}")).await?;
    let pod = &p["podcast"];
    let title = jstr(pod, &["title"]).unwrap_or_else(|| show.clone());
    if let Some(feed_url) = jstr(pod, &["feed_url"]) {
        if let Ok(f) = feed::fetch(http, &feed_url).await {
            if f.has_media() {
                let mut pl = feed::playlist(&feed_url, &f, "podbayfm:channel");
                pl.id = show;
                pl.title = title;
                pl.webpage_url = url.to_string();
                return Ok(Extracted::Playlist(pl));
            }
        }
    }
    let entries = pod["episodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let ts = jnum(e, &["timestamp"])? as i64;
            Some(Entry {
                url: format!("https://podbay.fm/p/{show}/e/{ts}"),
                id: jstr(e, &["_id"]).or_else(|| jstr(e, &["id"])),
                title: jstr(e, &["title"]),
                duration: jnum(e, &["duration"]),
                uploader: jstr(pod, &["author"]),
            })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist { id: show, title, extractor: "podbayfm:channel".into(), webpage_url: url.to_string(), uploader: jstr(pod, &["author"]), entries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(parts("https://podbay.fm/p/behind-the-bastards/e/1647338400"), Some(("behind-the-bastards".into(), Some("1647338400".into()))));
        assert_eq!(parts("https://podbay.fm/p/behind-the-bastards"), Some(("behind-the-bastards".into(), None)));
        assert_eq!(parts("https://podbay.fm/p/behind-the-bastards/"), Some(("behind-the-bastards".into(), None)));
        assert!(parts("https://podbay.fm/p/behind-the-bastards/reviews").is_none());
    }

    #[test]
    fn episode_data() {
        let e = serde_json::json!({"_id": "618e", "title": "Part One: Kissinger", "timestamp": 1647338400, "duration": 5001,
            "description": "<p>We begin</p>", "mediaURL": "https://podtrac.com/pts/redirect.mp3/pscrb.fm/rss/p/traffic.omny.fm/d/a/audio.mp3?x=1",
            "podcast": {"title": "Behind the Bastards"}});
        let m = episode(&e, "behind-the-bastards", "https://u").unwrap();
        assert_eq!((m.id.as_str(), m.title.as_str()), ("618e", "Part One: Kissinger"));
        assert_eq!(m.formats[0].url, "https://traffic.omny.fm/d/a/audio.mp3?x=1");
        assert_eq!(m.formats[0].acodec.as_deref(), Some("mp3"));
        assert_eq!(m.description.as_deref(), Some("We begin"));
        assert_eq!(m.upload_date.as_deref(), Some("20220315"));
    }
}
