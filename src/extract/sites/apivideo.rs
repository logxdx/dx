//! api.video (`embed.api.video/vod/<id>`, `vod.api.video/vod/<id>/...`, private videos with `?token=` or
//! `/token/<token>/`): the player's `player.json`, which names the HLS manifest, the MP4 (when the account enabled
//! it) and the poster. Pages with an api.video iframe are sent here by `generic`.

use crate::extract::util::{host, jstr, path_parts, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};

pub fn matches(url: &str) -> bool {
    video_ref(url).is_some()
}

/// (video id, private token).
fn video_ref(url: &str) -> Option<(String, Option<String>)> {
    let h = host(url);
    if !matches!(h.as_str(), "embed.api.video" | "vod.api.video") {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("vod") {
        return None;
    }
    let id = p.get(1).filter(|i| i.starts_with("vi") && i.len() >= 10 && i.chars().all(|c| c.is_ascii_alphanumeric()))?;
    let token = match p.get(2).map(String::as_str) {
        Some("token") => p.get(3).cloned(),
        _ => query_param(url, "token"),
    };
    Some((id.clone(), token.filter(|t| !t.is_empty())))
}

fn player_json_url(id: &str, token: Option<&str>) -> String {
    match token {
        Some(t) => format!("https://vod.api.video/vod/{id}/token/{t}/player.json"),
        None => format!("https://vod.api.video/vod/{id}/player.json"),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, _) = crate::extract::util::unsmuggle_referer(url);
    let (id, token) = video_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let d = match http.get_json(&player_json_url(&id, token.as_deref()), &[("Referer", "https://embed.api.video/")]).await {
        Ok(d) => d,
        Err(e) if e.code == "HTTP_FORBIDDEN" => return Err(ExtractError::login("api.video: this video is private (its link needs the ?token= the owner shares)")),
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable("api.video: no such video")),
        Err(e) => return Err(e),
    };
    let mut formats = Vec::new();
    if let Some(hls) = jstr(&d, &["video", "src"]) {
        formats.push(Format::hls("hls", &hls));
    }
    if let Some(mp4) = jstr(&d, &["video", "mp4"]) {
        // Only there when the account turned MP4 support on; otherwise the link answers 404.
        if let Ok((_, _, size)) = http.probe(&mp4, &[]).await {
            let mut f = Format::http("mp4", &mp4, "mp4");
            f.filesize = size;
            f.preference = Some(1);
            formats.push(f);
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("api.video: the player has no source for this video"));
    }
    let thumb = jstr(&d, &["video", "poster"]);
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["title"]).filter(|t| !t.is_empty()).unwrap_or_else(|| id.clone()),
        extractor: "apivideo".into(),
        webpage_url: format!("https://embed.api.video/vod/{id}"),
        description: jstr(&d, &["description"]).filter(|t| !t.is_empty()),
        thumbnail: thumb.clone(),
        thumbnails: thumb.map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        let id = "vi4blUQJFrYWbaG44NChkH27";
        assert_eq!(video_ref(&format!("https://embed.api.video/vod/{id}")), Some((id.into(), None)));
        assert_eq!(video_ref(&format!("https://embed.api.video/vod/{id}?token=abc")), Some((id.into(), Some("abc".into()))));
        assert_eq!(video_ref(&format!("https://vod.api.video/vod/{id}/token/abc/hls/manifest.m3u8")), Some((id.into(), Some("abc".into()))));
        assert_eq!(video_ref("https://api.video/what-is/embed/"), None);
        assert_eq!(player_json_url(id, Some("t")), format!("https://vod.api.video/vod/{id}/token/t/player.json"));
    }
}
