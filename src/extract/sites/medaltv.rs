//! Medal.tv clips (`medal.tv/games/<game>/clips/<id>`, `medal.tv/clips/<id>`) through the public content API: the
//! source MP4 and an HLS master playlist. A clip whose files are held back from guests falls back to its social-video
//! address, as yt-dlp does.

use crate::extract::util::{date_from_unix, host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    clip_id(url).is_some()
}

fn clip_id(url: &str) -> Option<String> {
    if host(url) != "medal.tv" {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "clips")?;
    let id = p.get(i + 1)?;
    (id.len() >= 5 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then(|| id.clone())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = clip_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, d) = http.get_json_status(&format!("https://medal.tv/api/content/{id}"), &[("Accept", "application/json")]).await?;
    if status == 404 || d.get("errorMessage").is_some() {
        return Err(ExtractError::new("NOT_FOUND", format!("Medal: {}", jstr(&d, &["errorMessage"]).unwrap_or_else(|| "clip not found".into()))));
    }
    let guest_only = |u: &str| u.contains("video/privacy-protected-guest");
    let mut formats = Vec::new();
    if let Some(u) = jstr(&d, &["contentUrl"]).filter(|u| !guest_only(u)) {
        let mut f = Format::http("http-source", &u, "mp4");
        f.preference = Some(1);
        f.width = jnum(&d, &["sourceWidth"]).map(|x| x as u32);
        f.height = jnum(&d, &["sourceHeight"]).map(|x| x as u32);
        formats.push(f);
    }
    if let Some(u) = jstr(&d, &["contentUrlHls"]).filter(|u| !guest_only(u)) {
        formats.push(Format::hls("hls", &u));
    }
    if formats.is_empty() {
        let (social, _) = http.get_text(&format!("https://medal.tv/api/content/{id}/socialVideoUrl"), &[]).await.map_err(|_| {
            ExtractError::login("Medal shows this clip only to signed-in users")
        })?;
        let mut f = Format::http("social-video", &social, "mp4");
        f.preference = Some(-1);
        formats.push(f);
    }
    let ts = jnum(&d, &["created"]).map(|ms| (ms / 1000.0) as i64);
    let poster = &d["poster"];
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&d, &["contentTitle"]).unwrap_or_else(|| id.clone()),
        extractor: "medaltv".into(),
        webpage_url: format!("https://medal.tv/clips/{id}"),
        description: jstr(&d, &["contentDescription"]).filter(|s| !s.is_empty()),
        uploader: jstr(poster, &["displayName"]),
        uploader_id: poster.get("userId").map(|v| match v {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        }),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&d, &["videoLengthSeconds"]),
        view_count: jnum(&d, &["views"]).map(|x| x as u64),
        like_count: jnum(&d, &["likes"]).map(|x| x as u64),
        thumbnail: jstr(&d, &["thumbnailUrl"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids() {
        assert_eq!(super::clip_id("https://medal.tv/games/valorant/clips/jTBFnLKdLy15K").as_deref(), Some("jTBFnLKdLy15K"));
        assert_eq!(super::clip_id("https://medal.tv/games/valorant/clips/2WRj40tpY_EU9?invite=x").as_deref(), Some("2WRj40tpY_EU9"));
        assert_eq!(super::clip_id("https://medal.tv/games/valorant"), None);
    }
}
