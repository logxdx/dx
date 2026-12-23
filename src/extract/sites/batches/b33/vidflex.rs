//! Vidflex, the video platform of Canadian sports and community sites (`video.hockeycanada.ca/<lang>/c/<slug>.<id>`,
//! `<name>.vidflex.tv/...`, and the other hosts yt-dlp lists): the page's content API answers a base64 player config
//! with the media sources (HLS and MP4); the page's JSON-LD gives title and description.

use super::common::cap;
use crate::extract::util::{base64_decode, host, json_ld, jstr, meta, parse_duration, unix_from_iso, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const HOSTS: &[&str] = &[
    "acactv.ca", "albertalacrossetv.com", "cjfltv.com", "figureitoutbaseball.com", "ocaalive.com", "pegasussports.tv", "praxisseries.ca",
    "silenticetv.com", "tuffhedemantv.com", "watchfuntv.com", "live.ofsaa.on.ca", "tv.procoro.ca", "tv.realcastmedia.net", "tv.fringetheatre.ca",
    "video.haisla.ca", "video.hockeycanada.ca", "video.huuayaht.org", "video.turningpointensemble.ca", "videos.livingworks.net",
    "videos.telusworldofscienceedmonton.ca", "watch.binghamtonbulldogs.com", "watch.rekindle.tv", "watch.wpca.com",
];

fn video_id(url: &str) -> Option<String> {
    let h = host(url);
    let raw_host = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    let vidflex_sub = raw_host.ends_with(".vidflex.tv") && raw_host.matches('.').count() == 2;
    if !(vidflex_sub || HOSTS.contains(&h.as_str()) || HOSTS.contains(&raw_host.as_str())) {
        return None;
    }
    cap(r"^https?://[^/]+/[a-z]{2}(?:-[a-z]{2})?/c/[\w-]+\.(\d+)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The formats of a player config's `media.source` list.
fn formats(config: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for s in config["media"]["source"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).filter(|u| u.starts_with("http")) else { continue };
        let ty = jstr(s, &["type"]).unwrap_or_default().to_ascii_lowercase();
        if ty.contains("mpegurl") || src.contains(".m3u8") {
            out.push(Format::hls("hls", &src));
        } else if ty.contains("mp4") {
            let br = cap(r"_(\d+)k\.mp4", &src, "");
            let mut f = Format::http(&br.as_ref().map(|b| format!("http-{b}")).unwrap_or_else(|| "http".into()), &src, "mp4");
            f.tbr = br.and_then(|b| b.parse().ok());
            out.push(f);
        } else {
            let ext = crate::extract::util::mime_ext(&ty).unwrap_or("mp4");
            out.push(Format::http(ext, &src, ext));
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/error/404") {
        return Err(ExtractError::unavailable("Vidflex: this video is gone"));
    }
    let api = cap(r#"content_api:\s*["'](https?://[^"']+)["']"#, &html, "").ok_or_else(|| ExtractError::parse("Vidflex: no content API link on the page"))?;
    let data = http.get_json(&api, &[("Referer", url)]).await?;
    let config: Value = jstr(&data, &["config"])
        .and_then(|c| base64_decode(&c))
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| ExtractError::parse("Vidflex: unreadable player config"))?;
    let formats = formats(&config);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Vidflex: no media in the player config"));
    }
    let cleaned = html.replace("/*<![CDATA[*/", "").replace("/*]]>*/", "");
    let ld = json_ld(&cleaned).into_iter().find(|v| v["@type"] == "VideoObject").unwrap_or(Value::Null);
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&ld, &["name"]).or_else(|| meta(&html, &["og:title"])).unwrap_or(id),
        extractor: "Vidflex".into(),
        webpage_url: url.to_string(),
        description: jstr(&ld, &["description"]).or_else(|| meta(&html, &["og:description"])),
        thumbnail: jstr(&ld, &["thumbnailUrl"]).or_else(|| jstr(&ld, &["thumbnailUrl", "0"])),
        duration: jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: jstr(&ld, &["keywords"]).map(|k| k.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://video.hockeycanada.ca/en-us/c/nwt-micd-up-with-jamie-lee-rattray.107486").as_deref(), Some("107486"));
        assert_eq!(video_id("https://myfbcgreenville.vidflex.tv/en/c/may-12th-2024.658").as_deref(), Some("658"));
        assert_eq!(video_id("https://www.figureitoutbaseball.com/en/c/fiob-podcast-14-dan-bertolini-ncaa-d1-head-coach-recorded-11-29-2018.1367").as_deref(), Some("1367"));
        assert_eq!(video_id("https://videos.telusworldofscienceedmonton.ca/en/c/the-aurora-project-timelapse-4.577").as_deref(), Some("577"));
        assert!(!matches("https://example.com/en/c/x.12"));
        assert!(!matches("https://a.b.vidflex.tv/en/c/x.12"));
        assert!(!matches("https://video.hockeycanada.ca/en/videos"));
    }

    #[test]
    fn config_formats() {
        let c = json!({"media": {"source": [
            {"src": "https://cdn/x/master.m3u8", "type": "application/x-mpegURL"},
            {"src": "https://cdn/x/v_1500k.mp4", "type": "video/mp4"},
            {"src": "", "type": "video/mp4"}
        ]}});
        let f = formats(&c);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "http-1500");
        assert_eq!(f[1].tbr, Some(1500.0));
    }
}
