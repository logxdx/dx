//! iHeartRadio podcasts: episodes (`iheart.com/podcast/<show>-<id>/episode/<slug>-<id>/`) and shows
//! (`iheart.com/podcast/<show>-<id>/`), through `api.iheart.com/api/v3/podcast` (as yt-dlp does).

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

const API: &str = "https://api.iheart.com/api/v3/podcast";

pub fn matches(url: &str) -> bool {
    matches!(host(url).as_str(), "iheart.com" | "iheartpodcastnetwork.com") && ids(url).0.is_some()
}

fn trailing_id(seg: &str) -> Option<String> {
    let id = seg.rsplit('-').next()?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
}

/// (show id, episode id).
fn ids(url: &str) -> (Option<String>, Option<String>) {
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("podcast") {
        return (None, None);
    }
    let show = p.get(1).and_then(|s| trailing_id(s));
    let ep = (p.get(2).map(String::as_str) == Some("episode")).then(|| p.get(3).and_then(|s| trailing_id(s))).flatten();
    (show, ep)
}

fn slug(s: &str) -> String {
    let s: String = s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    s.split('-').filter(|x| !x.is_empty()).collect::<Vec<_>>().join("-")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (show, ep) = ids(url);
    let show = show.ok_or_else(|| ExtractError::unsupported(url))?;
    if let Some(ep) = ep {
        let d = http.get_json(&format!("{API}/episodes/{ep}"), &[]).await?;
        let e = &d["episode"];
        let media = jstr(e, &["mediaUrl"]).ok_or_else(|| ExtractError::unavailable("iHeartRadio gave no audio for this episode"))?;
        let ext = crate::extract::util::url_ext(&media).filter(|x| matches!(x.as_str(), "mp3" | "m4a" | "aac" | "mp4")).unwrap_or_else(|| "mp3".into());
        let ts = jnum(e, &["startDate"]).map(|ms| (ms / 1000.0) as i64);
        let podcast = http.get_json(&format!("{API}/podcasts/{show}"), &[]).await.ok();
        let fmt = if ext == "mp4" { Format::http(&ext, &media, &ext) } else { Format::http(&ext, &media, &ext).audio_only(if ext == "mp3" { "mp3" } else { "aac" }) };
        return Ok(Extracted::Video(Media {
            id: ep,
            title: jstr(e, &["title"]).unwrap_or_else(|| "episode".into()),
            extractor: "iheartradio".into(),
            webpage_url: url.split('?').next().unwrap_or(url).to_string(),
            description: jstr(e, &["description"]).map(|d| super::feed::clean_html(&d)),
            duration: jnum(e, &["duration"]),
            timestamp: ts,
            upload_date: ts.map(date_from_unix),
            age_limit: e["isExplicit"].as_bool().map(|x| if x { 18 } else { 0 }),
            thumbnail: jstr(e, &["imageUrl"]),
            channel: podcast.as_ref().and_then(|p| jstr(p, &["title"])),
            channel_id: Some(show),
            uploader: podcast.as_ref().and_then(|p| jstr(p, &["title"])),
            formats: vec![fmt],
            ..Default::default()
        }));
    }
    let podcast = http.get_json(&format!("{API}/podcasts/{show}"), &[]).await?;
    let show_slug = jstr(&podcast, &["slug"]).unwrap_or_else(|| "podcast".into());
    let d = http.get_json(&format!("{API}/podcasts/{show}/episodes?limit=1000000000"), &[]).await?;
    let entries = d["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let id = jstr(e, &["id"])?;
            let title = jstr(e, &["title"]);
            Some(Entry {
                url: format!("https://www.iheart.com/podcast/{show_slug}-{show}/episode/{}-{id}/", slug(title.as_deref().unwrap_or("episode"))),
                id: Some(id),
                title,
                duration: jnum(e, &["duration"]),
                uploader: None,
            })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: show.clone(),
        title: jstr(&podcast, &["title"]).unwrap_or(show),
        extractor: "iheartradio:podcast".into(),
        webpage_url: url.split('?').next().unwrap_or(url).to_string(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let u = "https://www.iheart.com/podcast/105-behind-the-bastards-29236323/episode/part-one-alexander-lukashenko-the-dictator-70346499/?embed=true";
        assert_eq!(ids(u), (Some("29236323".into()), Some("70346499".into())));
        assert_eq!(ids("https://www.iheart.com/podcast/105-behind-the-bastards-29236323/"), (Some("29236323".into()), None));
        assert!(!matches("https://www.iheart.com/live/z100-1469/"));
        assert_eq!(slug("Part One: Alexander's \"Thing\""), "part-one-alexander-s-thing");
    }
}
