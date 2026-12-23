//! Vidio videos (`vidio.com/watch/<n>-<slug>`, `/embed/<n>-<slug>`): a guest API key from `vidio.com/auth`, then the
//! video API, which gives the metadata and an HLS playlist. Premier (subscription) videos need a signed-in session.
//! Also Vidio Premier series (`vidio.com/premier/<n>/<slug>`: a playlist of its playlists, each opened as
//! `<series>#dx-item=<playlist id>`) and live channels (`vidio.com/live/<n>-<slug>`: an HLS with a stream token;
//! premium channels need a subscribed session, DRM ones answer DRM_PROTECTED).

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some() || premier_id(url).is_some() || live_id(url).is_some()
}

/// `vidio.com/premier/<n>/<slug>`: (series id, slug).
fn premier_id(url: &str) -> Option<(String, String)> {
    if host(url) != "vidio.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [k, id, slug, ..] if k == "premier" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some((id.clone(), slug.clone())),
        _ => None,
    }
}

/// `vidio.com/live/<n>-<slug>`: the channel id.
fn live_id(url: &str) -> Option<String> {
    if host(url) != "vidio.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [k, rest, ..] if k == "live" => {
            let (id, slug) = rest.split_once('-')?;
            (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && !slug.is_empty()).then(|| id.to_string())
        }
        _ => None,
    }
}

async fn api_key(http: &Http) -> Result<String> {
    let auth = http.post_empty("https://www.vidio.com/auth", &[]).await?;
    jstr(&auth, &["api_key"]).ok_or_else(|| ExtractError::parse("Vidio: no API key"))
}

async fn call_api(http: &Http, key: &str, url: &str) -> Result<serde_json::Value> {
    http.get_json(url, &[("Content-Type", "application/vnd.api+json"), ("X-API-KEY", key)]).await
}

async fn premier(http: &Http, url: &str, series: &str, slug: &str) -> Result<Extracted> {
    let key = api_key(http).await?;
    let base = url.split('#').next().unwrap_or(url);
    let lists = call_api(http, &key, &format!("https://api.vidio.com/content_profiles/{series}/playlists")).await?;
    let lists = lists["data"].as_array().cloned().unwrap_or_default();
    if let Some((_, want)) = url.split_once("#dx-item=") {
        // One of the series' playlists: its videos, page by page.
        let pl = lists
            .iter()
            .find(|p| jstr(p, &["id"]).as_deref() == Some(want))
            .ok_or_else(|| ExtractError::unavailable("Vidio: no such playlist in this series"))?;
        let mut next = jstr(pl, &["relationships", "videos", "links", "related"]);
        let mut entries = Vec::new();
        let mut pages = 0;
        while let Some(page) = next.take() {
            let j = call_api(http, &key, &page).await?;
            for v in j["data"].as_array().into_iter().flatten() {
                if let Some(link) = jstr(v, &["links", "watchpage"]) {
                    entries.push(Entry {
                        url: link,
                        id: jstr(v, &["id"]),
                        title: jstr(v, &["attributes", "title"]),
                        duration: jnum(v, &["attributes", "duration"]),
                        ..Default::default()
                    });
                }
            }
            pages += 1;
            next = jstr(&j, &["links", "next"]).filter(|_| pages < 200);
        }
        return Ok(Extracted::Playlist(Playlist {
            id: want.to_string(),
            title: jstr(pl, &["attributes", "name"]).unwrap_or_else(|| want.to_string()),
            extractor: "VidioPremier".into(),
            webpage_url: url.to_string(),
            entries,
            ..Default::default()
        }));
    }
    let entries = lists
        .iter()
        .filter_map(|p| {
            let id = jstr(p, &["id"])?;
            Some(Entry { url: format!("{base}#dx-item={id}"), title: jstr(p, &["attributes", "name"]), id: Some(id), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: series.to_string(),
        title: slug.to_string(),
        extractor: "VidioPremier".into(),
        webpage_url: base.to_string(),
        entries,
        ..Default::default()
    }))
}

async fn live(http: &Http, url: &str, id: &str) -> Result<Extracted> {
    let key = api_key(http).await?;
    let data = call_api(http, &key, &format!("https://www.vidio.com/api/livestreamings/{id}/detail")).await?;
    let meta = &data["livestreamings"][0];
    if !meta.is_object() {
        return Err(ExtractError::unavailable("Vidio: live channel not found"));
    }
    if meta["is_drm"].as_bool() == Some(true) {
        return Err(ExtractError::drm("Vidio"));
    }
    let mut formats = Vec::new();
    if meta["is_premium"].as_bool() == Some(true) {
        let s = http.get_json(&format!("https://www.vidio.com/interactions_stream.json?video_id={id}&type=livestreamings"), &[]).await?;
        let src = jstr(&s, &["source"]).filter(|u| !u.is_empty() && u != "false");
        let dash = jstr(&s, &["source_dash"]).filter(|u| !u.is_empty() && u != "false");
        let Some(u) = src else {
            return Err(if dash.is_some() {
                ExtractError::unavailable("Vidio: this live channel only has a DASH stream, which yt-dlp doesn't read either")
            } else {
                ExtractError::login("Vidio: this live channel needs a signed-in session with the right subscription (--cookies)")
            });
        };
        formats.push(Format::hls("hls", &format!("{u}?{}", live_token(http, id).await?)));
    } else {
        if let Some(u) = jstr(meta, &["stream_token_url"]).filter(|u| !u.is_empty()) {
            formats.push(Format::hls("hls-token", &format!("{u}?{}", live_token(http, id).await?)));
        }
        if let Some(u) = jstr(meta, &["stream_url"]).filter(|u| !u.is_empty()) {
            formats.push(Format::hls("hls", &u));
        }
    }
    if formats.is_empty() {
        // Newer answers no longer list the stream links of free channels; the player asks the stream endpoint.
        let s = http.get_json(&format!("https://www.vidio.com/interactions_stream.json?video_id={id}&type=livestreamings"), &[]).await.unwrap_or_default();
        if let Some(u) = jstr(&s, &["source"]).filter(|u| u.starts_with("http")) {
            formats.push(Format::hls("hls", &u));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Vidio returned no streams for this channel (its live channels may play only in Indonesia)"));
    }
    let user = &data["users"][0];
    let ts = jstr(meta, &["start_time"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(meta, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "VidioLive".into(),
        webpage_url: url.to_string(),
        description: jstr(meta, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        thumbnail: jstr(meta, &["image"]),
        like_count: jnum(meta, &["like"]).map(|x| x as u64),
        uploader: jstr(user, &["name"]),
        uploader_id: jstr(user, &["username"]),
        timestamp: ts,
        is_live: Some(true),
        formats,
        ..Default::default()
    }))
}

/// The query a live channel's HLS link needs (`vidio.com/live/<id>/tokens`).
async fn live_token(http: &Http, id: &str) -> Result<String> {
    let t = http.post_empty(&format!("https://www.vidio.com/live/{id}/tokens"), &[]).await?;
    Ok(jstr(&t, &["token"]).unwrap_or_default())
}

fn video_id(url: &str) -> Option<String> {
    if host(url) != "vidio.com" {
        return None;
    }
    let p = path_parts(url);
    if !matches!(p.first().map(String::as_str), Some("watch" | "embed")) {
        return None;
    }
    let id: String = p.get(1)?.chars().take_while(char::is_ascii_digit).collect();
    (!id.is_empty()).then_some(id)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((series, slug)) = premier_id(url) {
        return premier(http, url, &series, &slug).await;
    }
    if let Some(id) = live_id(url) {
        return live(http, url, &id).await;
    }
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let key = api_key(http).await?;
    let (status, data) = http
        .get_json_status(&format!("https://api.vidio.com/videos/{id}"), &[("Content-Type", "application/vnd.api+json"), ("X-API-KEY", &key)])
        .await?;
    if status == 404 {
        return Err(ExtractError::unavailable("Vidio: video not found"));
    }
    if status >= 400 {
        return Err(ExtractError::unavailable(format!("Vidio answered HTTP {status}")));
    }
    let video = &data["videos"][0];
    if !video.is_object() {
        return Err(ExtractError::unavailable("Vidio: video not found"));
    }
    let mut formats = Vec::new();
    if video["is_premium"].as_bool() == Some(true) {
        let s = http.get_json(&format!("https://www.vidio.com/interactions_stream.json?video_id={id}&type=videos"), &[]).await?;
        if let Some(u) = jstr(&s, &["source"]) {
            formats.push(Format::hls("hls", &u));
        }
        if let Some(u) = jstr(&s, &["source_dash"]) {
            formats.push(Format::dash("dash", &u));
        }
        if formats.is_empty() {
            return Err(ExtractError::login("Vidio: this video needs a signed-in session with the right subscription (--cookies)"));
        }
    } else if let Some(u) = jstr(&data, &["clips", "0", "hls_url"]) {
        formats.push(Format::hls("hls", &u));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Vidio returned no streams"));
    }
    let ts = jstr(video, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let user = &data["users"][0];
    let channel = &data["channels"][0];
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(video, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.clone()),
        extractor: "vidio".into(),
        webpage_url: jstr(video, &["watchpage_url"]).unwrap_or_else(|| format!("https://www.vidio.com/watch/{id}")),
        description: jstr(video, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        uploader: jstr(user, &["name"]),
        uploader_id: jstr(user, &["username"]),
        channel: jstr(channel, &["name"]),
        channel_id: jstr(channel, &["id"]),
        duration: jnum(video, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(video, &["total_view_count"]).map(|x| x as u64),
        like_count: jnum(video, &["total_likes"]).map(|x| x as u64),
        thumbnail: jstr(video, &["image_url_medium"]),
        age_limit: video["adult_content"].as_bool().map(|a| if a { 18 } else { 0 }),
        tags: video["tag_list"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::video_id("http://www.vidio.com/watch/165683-dj_ambred-booyah-live-2015").as_deref(), Some("165683"));
        assert_eq!(super::video_id("https://www.vidio.com/embed/7115874-fakta-temuan").as_deref(), Some("7115874"));
        assert_eq!(super::video_id("https://www.vidio.com/watch/7115874").as_deref(), Some("7115874"));
        assert_eq!(super::video_id("https://www.vidio.com/live/204-sctv"), None);
        assert_eq!(super::live_id("https://www.vidio.com/live/204-sctv").as_deref(), Some("204"));
        assert_eq!(super::live_id("https://www.vidio.com/live/6299-bein-1").as_deref(), Some("6299"));
        assert_eq!(super::premier_id("https://www.vidio.com/premier/2885/badai-pasti-berlalu"), Some(("2885".into(), "badai-pasti-berlalu".into())));
        assert!(super::matches("https://www.vidio.com/premier/2567/sosmed"));
        assert!(!super::matches("https://www.vidio.com/premier/abc/x"));
    }
}
