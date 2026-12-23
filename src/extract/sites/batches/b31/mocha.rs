//! Mocha Video (`video.mocha.com.vn/<slug>-v<id>`): the `getVideoDetail` API the site's player calls gives the HLS
//! playlist of each resolution and the original stream. yt-dlp's `:8081` API port no longer answers; the player's own
//! HTTPS endpoint, keyed by the page link with `.html`, does.

use crate::extract::util::{enc, jnum, jstr, ju64, path_parts, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://apivideo.mocha.com.vn/onMediaBackendBiz/mochavideo/getVideoDetail";

/// The slug of a video link.
fn slug(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()? != "video.mocha.com.vn" {
        return None;
    }
    let p = path_parts(url);
    let s = p.first()?.trim_end_matches(".html");
    (!s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')).then(|| s.to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn media(d: &Value, slug: &str, url: &str) -> Result<Media> {
    let id = d["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(d, &["id"])).ok_or_else(|| ExtractError::unavailable("Mocha: this video does not exist"))?;
    let mut formats = Vec::new();
    let original = jstr(d, &["original_path"]).filter(|u| u.starts_with("http"));
    // An HLS master as the original already lists every resolution (with bitrates); the per-resolution media playlists
    // are then the same streams without that data, so they are only used when there is no master.
    let master = original.as_deref().is_some_and(|u| url_ext(u).as_deref() == Some("m3u8"));
    if !master {
        for r in d["list_resolution"].as_array().into_iter().flatten() {
            let Some(u) = jstr(r, &["video_path"]).filter(|u| u.starts_with("http")) else { continue };
            let mut f = Format::hls(&format!("hls-{}", jstr(r, &["key"]).unwrap_or_else(|| formats.len().to_string())), &u);
            f.height = jstr(r, &["key"]).and_then(|k| k.parse().ok());
            formats.push(f);
        }
    }
    if let Some(u) = original {
        if master {
            formats.push(Format::hls("hls", &u));
        } else {
            formats.push(Format::http("original", &u, "mp4"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Mocha: no stream for this video"));
    }
    let ts = jnum(d, &["publish_time"]).filter(|t| *t > 0.0).map(|t| (t / 1000.0) as i64);
    let channel = &d["channels"][0];
    Ok(Media {
        id,
        title: jstr(d, &["name"]).unwrap_or_else(|| slug.to_string()),
        extractor: "MochaVideo".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["description"]).filter(|s| !s.trim().is_empty()),
        duration: jnum(d, &["durationS"]),
        view_count: ju64(d, &["total_view"]),
        like_count: ju64(d, &["total_like"]),
        thumbnail: jstr(d, &["image_path_thumb"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        is_live: d["isLive"].as_u64().map(|n| n != 0).or_else(|| d["isLive"].as_bool()),
        channel: jstr(channel, &["name"]),
        channel_id: channel["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(channel, &["id"])),
        tags: d["categories"].as_array().into_iter().flatten().filter_map(|c| jstr(c, &["categoryname"])).collect(),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let s = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = format!("https://video.mocha.com.vn/{s}.html");
    let v = http.get_json(&format!("{API}?url={}&token=", enc(&page)), &[]).await?;
    Ok(Extracted::Video(media(&v["data"]["videoDetail"], &s, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            slug("http://video.mocha.com.vn/chuyen-meo-gia-su-tu-thong-diep-cuoc-song-v18694039").as_deref(),
            Some("chuyen-meo-gia-su-tu-thong-diep-cuoc-song-v18694039")
        );
        assert_eq!(slug("https://video.mocha.com.vn/a-v1.html").as_deref(), Some("a-v1"));
        assert!(!matches("https://mocha.com.vn/a-v1"));
    }

    #[test]
    fn parse() {
        let v: Value = serde_json::from_str(r#"{"id":20229711,"name":"Ep 30","durationS":818,"publish_time":1789909200000,"original_path":"https://m/p.mp4/playlist.m3u8","list_resolution":[{"key":"720","video_path":"https://m/p_720.m3u8"}],"channels":[{"id":210124,"name":"Ch"}],"categories":[{"categoryname":"Phim"}],"isLive":0}"#).unwrap();
        let m = media(&v, "s", "u").unwrap();
        assert_eq!(m.id, "20229711");
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.formats[0].format_id, "hls");
        let mut plain = v.clone();
        plain["original_path"] = Value::String("https://m/p.mp4".into());
        let m2 = media(&plain, "s", "u").unwrap();
        assert_eq!(m2.formats.len(), 2);
        assert_eq!(m2.formats[0].height, Some(720));
        assert_eq!(m.upload_date.as_deref(), Some("20260920"));
        assert_eq!(m.channel_id.as_deref(), Some("210124"));
        let empty: Value = serde_json::from_str(r#"{"publish_time":0,"isLive":0}"#).unwrap();
        assert_eq!(media(&empty, "s", "u").unwrap_err().code, "VIDEO_UNAVAILABLE");
    }
}
