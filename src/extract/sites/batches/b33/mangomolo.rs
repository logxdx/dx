//! Mangomolo's video player (`player.mangomolo.com/v1/video?id=<n>&user_id=..&signature=..`, or the older
//! `admin.mangomolo.com/analytics/index.php/customers/embed/video?id=<n>&...`), embedded by Arabic broadcasters'
//! sites: the player page's Wowza HLS playlist (yt-dlp's MangomoloVideo). The link's own query (with its signature) is
//! what the player page wants; a page that embeds the player is sent as the Referer.

use super::common::{cap, hidden_inputs};
use crate::extract::util::unsmuggle_referer;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

/// (video id, the link's query).
fn parts(url: &str) -> Option<(String, String)> {
    let url = unsmuggle_referer(url).0;
    let rest = url.strip_prefix("https:").or_else(|| url.strip_prefix("http:")).unwrap_or(&url);
    let rest = rest.strip_prefix("//admin.mangomolo.com/analytics/index.php/customers/embed/").or_else(|| rest.strip_prefix("//player.mangomolo.com/v1/"))?;
    let (kind, query) = rest.split_once('?')?;
    if kind != "video" {
        return None;
    }
    let query = query.split('#').next().unwrap_or_default().to_string();
    let id = cap(r"(?:^|&)id=(\d+)", &query, "")?;
    Some((id, query))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, query) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let referer = unsmuggle_referer(url).1;
    let player = format!("https://player.mangomolo.com/v1/video?{query}");
    let headers: Vec<(&str, &str)> = referer.as_deref().map(|r| vec![("Referer", r)]).unwrap_or_default();
    let (_, page) = http.get_text(&player, &headers).await.map_err(|e| {
        if e.code == "HTTP_FORBIDDEN" {
            ExtractError::unavailable("Mangomolo: the player refused this link (its signature may have expired; open it from the page that embeds it)")
        } else {
            e
        }
    })?;
    let hls = cap(r#"(?:file|src)\s*:\s*"(https?://[^"]+?/playlist\.m3u8)"#, &page, "")
        .ok_or_else(|| ExtractError::unavailable("Mangomolo: no stream on the player page"))?;
    let inputs = hidden_inputs(&page);
    let mut f = Format::hls("hls", &hls);
    f.http_headers.insert("Referer".into(), "https://player.mangomolo.com/".into());
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: id,
        extractor: "mangomolo:video".into(),
        webpage_url: player,
        uploader_id: inputs.get("userid").cloned().filter(|s| !s.is_empty()),
        duration: inputs.get("duration").and_then(|d| d.parse().ok()),
        is_live: Some(false),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = "https://player.mangomolo.com/v1/video?id=29431242&user_id=168&signature=b40e58d964532fe09bf81fc08d850752&autoplay=true";
        assert_eq!(parts(u).map(|p| p.0).as_deref(), Some("29431242"));
        assert_eq!(parts(u).unwrap().1, "id=29431242&user_id=168&signature=b40e58d964532fe09bf81fc08d850752&autoplay=true");
        assert!(matches("//admin.mangomolo.com/analytics/index.php/customers/embed/video?user_id=1&id=55"));
        assert!(!matches("https://player.mangomolo.com/v1/live?channelid=MTk1&signature=x"));
        assert!(!matches("https://player.mangomolo.com/v1/video?user_id=1"));
    }
}
