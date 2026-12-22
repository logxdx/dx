//! Picarto: live channels (`picarto.tv/<channel>`) and recorded streams (`picarto.tv/<channel>/videos/<id>`,
//! `picarto.tv/<channel>/profile/videos/<id>`, `picarto.tv/videopopout/<id>`), through the site's public GraphQL API.
//! A live channel plays from its load balancer's HLS; a recording from the recording server's HLS.

use crate::extract::util::{enc, host, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://ptvintern.picarto.tv/ptvapi";

#[derive(Debug, PartialEq)]
enum Target {
    Live(String),
    Vod(String),
}

const RESERVED: &[&str] = &[
    "communities", "explore", "search", "settings", "login", "register", "site", "about", "help", "terms", "privacy",
    "videopopout", "chatpopout", "streampopout", "subscriptions", "following", "dashboard", "messages", "events",
];

fn safe(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '+')
}

fn target(url: &str) -> Option<Target> {
    if host(url) != "picarto.tv" {
        return None;
    }
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["videopopout", id] if safe(id) => Some(Target::Vod(id.to_string())),
        [ch, "videos", id] | [ch, "profile", "videos", id] if safe(ch) && safe(id) => Some(Target::Vod(id.to_string())),
        [ch] if safe(ch) && !RESERVED.contains(&ch.to_ascii_lowercase().as_str()) => Some(Target::Live(ch.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    target(url).is_some()
}

async fn gql(http: &Http, query: &str) -> Result<Value> {
    // The API refuses GETs without a JSON content type as possible CSRF.
    let d = http
        .get_json(&format!("{API}?query={}", enc(query)), &[("Accept", "*/*"), ("Content-Type", "application/json")])
        .await?;
    if let Some(msg) = d["errors"][0]["message"].as_str() {
        return Err(ExtractError::parse(format!("Picarto: {msg}")));
    }
    Ok(d["data"].clone())
}

fn age_limit(v: &Value) -> Option<u32> {
    v.as_bool().map(|a| if a { 18 } else { 0 })
}

/// The recording's HLS playlist: on the server its thumbnail comes from, named after its file.
fn vod_playlist(image_url: &str, file_name: &str) -> Option<String> {
    let u = url::Url::parse(image_url).ok()?;
    Some(format!("https://{}/stream/hls/{file_name}/index.m3u8", u.host_str()?))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match target(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Target::Live(name) => {
            let q = format!(
                r#"{{ channel(name: "{name}") {{ adult id name online stream_name title }} getLoadBalancerUrl(channel_name: "{name}") {{ url }} }}"#
            );
            let d = gql(http, &q).await?;
            let ch = &d["channel"];
            if !ch.is_object() {
                return Err(ExtractError::unavailable(format!("Picarto: no channel named {name}")));
            }
            if ch["online"] == Value::Bool(false) || ch["online"] == 0 {
                return Err(ExtractError::new("NOT_LIVE", format!("Picarto: {name} is not live now")));
            }
            let stream = jstr(ch, &["stream_name"]).ok_or_else(|| ExtractError::parse("Picarto: no stream name"))?;
            let lb = jstr(&d, &["getLoadBalancerUrl", "url"]).ok_or_else(|| ExtractError::parse("Picarto: no load balancer"))?;
            let lb = lb.trim_end_matches('/').replacen("http://", "https://", 1);
            let cdn = http.get_json(&format!("{lb}/stream/json_{stream}.js"), &[]).await?;
            let mut formats = Vec::new();
            for s in cdn["source"].as_array().into_iter().flatten() {
                let (Some(t), Some(u)) = (jstr(s, &["type"]), jstr(s, &["url"])) else { continue };
                match t.as_str() {
                    // dx records a live stream as the progressive MP4 (the HLS playlist has no end, which the stream
                    // downloader refuses), so that one comes first.
                    "html5/application/vnd.apple.mpegurl" => {
                        let mut f = Format::hls("hls", &u);
                        f.preference = Some(-10);
                        formats.push(f);
                    }
                    "html5/video/mp4" => formats.push(Format::http("progressive", &u, "mp4")),
                    _ => {}
                }
            }
            if formats.is_empty() {
                return Err(ExtractError::unavailable("Picarto: the stream has no playable source"));
            }
            let display = jstr(ch, &["name"]).unwrap_or(name.clone());
            Ok(Extracted::Video(Media {
                id: display.clone(),
                title: jstr(ch, &["title"]).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| format!("{display} live")),
                extractor: "picarto".into(),
                webpage_url: format!("https://picarto.tv/{display}"),
                uploader: Some(display.clone()),
                uploader_id: Some(display.clone()),
                channel: Some(display.clone()),
                channel_id: jstr(ch, &["id"]),
                is_live: Some(true),
                age_limit: age_limit(&ch["adult"]),
                formats,
                ..Default::default()
            }))
        }
        Target::Vod(id) => {
            let q = format!(
                r#"{{ video(id: "{id}") {{ id title adult file_name video_recording_image_url channel {{ name }} }} }}"#
            );
            let d = gql(http, &q).await?;
            let v = &d["video"];
            let (Some(file), Some(img)) = (jstr(v, &["file_name"]), jstr(v, &["video_recording_image_url"])) else {
                return Err(ExtractError::unavailable(format!("Picarto: recording {id} not found")));
            };
            let m3u8 = vod_playlist(&img, &file).ok_or_else(|| ExtractError::parse("Picarto: bad recording server"))?;
            let channel = jstr(v, &["channel", "name"]);
            let vid = jstr(v, &["id"]).unwrap_or(id.clone());
            Ok(Extracted::Video(Media {
                id: vid.clone(),
                title: jstr(v, &["title"]).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| file.clone()),
                extractor: "picarto:vod".into(),
                webpage_url: match &channel {
                    Some(c) => format!("https://picarto.tv/{c}/videos/{vid}"),
                    None => format!("https://picarto.tv/videopopout/{vid}"),
                },
                uploader: channel.clone(),
                channel,
                age_limit: age_limit(&v["adult"]),
                thumbnail: Some(img),
                formats: vec![Format::hls("hls", &m3u8)],
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(target("https://picarto.tv/Setz"), Some(Target::Live("Setz".into())));
        assert_eq!(target("https://picarto.tv/ArtofZod/videos/771008"), Some(Target::Vod("771008".into())));
        assert_eq!(target("https://picarto.tv/DrechuArt/profile/videos/400347"), Some(Target::Vod("400347".into())));
        assert_eq!(target("https://picarto.tv/videopopout/ArtofZod_2017.12.12.00.13.23.flv"), Some(Target::Vod("ArtofZod_2017.12.12.00.13.23.flv".into())));
        assert_eq!(target("https://picarto.tv/explore"), None);
        assert_eq!(target("https://example.com/Setz"), None);
    }

    #[test]
    fn recording_playlist() {
        assert_eq!(
            vod_playlist("https://recording-eu-1.picarto.tv//thumbs/golive/a/ar/ArtofZod/x.mkv.jpg", "govod+golive+x.mkv").as_deref(),
            Some("https://recording-eu-1.picarto.tv/stream/hls/govod+golive+x.mkv/index.m3u8")
        );
    }
}
