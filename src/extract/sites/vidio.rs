//! Vidio videos (`vidio.com/watch/<n>-<slug>`, `/embed/<n>-<slug>`): a guest API key from `vidio.com/auth`, then the
//! video API, which gives the metadata and an HLS playlist. Premier (subscription) videos need a signed-in session.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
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
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let auth = http.post_empty("https://www.vidio.com/auth", &[]).await?;
    let key = jstr(&auth, &["api_key"]).ok_or_else(|| ExtractError::parse("Vidio: no API key"))?;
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
    }
}
