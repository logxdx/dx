//! Pocket Casts: podcasts and episodes (`pocketcasts.com/podcast/<slug>/<uuid>[/<slug>/<episode uuid>]`, and the
//! `pca.st` share links that redirect there) through the public `podcast-api.pocketcasts.com/podcast/full/<uuid>`
//! document, which lists every episode with its audio link.

use crate::extract::util::{date_from_unix, host, jnum, jstr, ju64, path_parts, unix_from_iso, url_ext};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    match host(url).as_str() {
        "pocketcasts.com" | "play.pocketcasts.com" => !uuids(url).is_empty(),
        "pca.st" => !path_parts(url).is_empty(),
        _ => false,
    }
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.chars().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

fn uuids(url: &str) -> Vec<String> {
    path_parts(url).into_iter().filter(|s| is_uuid(s)).collect()
}

/// Where a `pca.st` link leads (the page itself may refuse automated clients, so only its address is used).
async fn resolve_short(http: &Http, url: &str) -> Result<String> {
    let r = http
        .client()
        .get(url)
        .header("User-Agent", http.user_agent.as_str())
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("{url}: {e}")))?;
    Ok(r.url().to_string())
}

fn episode_media(p: &Value, e: &Value, puuid: &str, page: &str) -> Option<Media> {
    let link = jstr(e, &["url"])?;
    let mime = jstr(e, &["file_type"]).unwrap_or_default();
    let ext = url_ext(&link)
        .filter(|x| matches!(x.as_str(), "mp3" | "m4a" | "aac" | "mp4" | "m4v" | "mov" | "ogg" | "opus"))
        .or_else(|| crate::extract::util::mime_ext(&mime).map(str::to_string))
        .unwrap_or_else(|| "mp3".into());
    let mut f = Format::http(&ext, &link, &ext);
    if !mime.starts_with("video/") && !matches!(ext.as_str(), "mp4" | "m4v" | "mov") {
        f = f.audio_only(match ext.as_str() {
            "m4a" | "aac" => "aac",
            "ogg" => "vorbis",
            x => x,
        });
    }
    f.filesize_approx = ju64(e, &["file_size"]).filter(|s| *s > 10_000);
    let ts = jstr(e, &["published"]).and_then(|t| unix_from_iso(&t));
    let thumb = format!("https://static.pocketcasts.com/discover/images/960/{puuid}.jpg");
    Some(Media {
        id: jstr(e, &["uuid"])?,
        title: jstr(e, &["title"]).unwrap_or_else(|| "episode".into()),
        extractor: "pocketcasts".into(),
        webpage_url: page.to_string(),
        duration: jnum(e, &["duration"]).filter(|d| *d > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(p, &["author"]),
        channel: jstr(p, &["title"]),
        channel_id: Some(puuid.to_string()),
        thumbnail: Some(thumb.clone()),
        thumbnails: vec![Thumbnail { url: thumb, width: Some(960), height: Some(960) }],
        formats: vec![f],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let mut page = url.split(['?', '#']).next().unwrap_or(url).to_string();
    if host(&page) == "pca.st" {
        page = resolve_short(http, &page).await?;
    }
    let ids = uuids(&page);
    let puuid = ids.first().cloned().ok_or_else(|| ExtractError::unsupported(url))?;
    let d = http.get_json(&format!("https://podcast-api.pocketcasts.com/podcast/full/{puuid}"), &[]).await?;
    let p = &d["podcast"];
    let episodes = p["episodes"].as_array().cloned().unwrap_or_default();
    let pslug = jstr(p, &["slug"]).unwrap_or_else(|| "podcast".into());
    if let Some(euuid) = ids.get(1) {
        let e = episodes
            .iter()
            .find(|e| jstr(e, &["uuid"]).as_deref() == Some(euuid.as_str()))
            .ok_or_else(|| ExtractError::unavailable("Pocket Casts: episode not found in the podcast"))?;
        let m = episode_media(p, e, &puuid, &page).ok_or_else(|| ExtractError::unavailable("Pocket Casts: no audio for this episode"))?;
        return Ok(Extracted::Video(m));
    }
    let entries = episodes
        .iter()
        .filter_map(|e| {
            let eu = jstr(e, &["uuid"])?;
            Some(Entry {
                url: format!("https://pocketcasts.com/podcast/{pslug}/{puuid}/{}/{eu}", jstr(e, &["slug"]).unwrap_or_else(|| "episode".into())),
                id: Some(eu),
                title: jstr(e, &["title"]),
                duration: jnum(e, &["duration"]),
                uploader: None,
            })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: puuid.clone(),
        title: jstr(p, &["title"]).unwrap_or(puuid),
        extractor: "pocketcasts:podcast".into(),
        webpage_url: page,
        uploader: jstr(p, &["author"]),
        entries,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        let u = "https://pocketcasts.com/podcast/christmas-past/000ec570-8327-0134-905b-3327a14bcdba/backstory-the-feast-of-stephen/9e111d53-fb20-42dd-a27a-d180c78828f3";
        assert_eq!(super::uuids(u).len(), 2);
        assert!(super::matches(u));
        assert!(super::matches("https://pca.st/episode/9e111d53-fb20-42dd-a27a-d180c78828f3"));
        assert!(super::matches("https://pca.st/abcd1234"));
        assert!(!super::matches("https://pocketcasts.com/features"));
    }
}
