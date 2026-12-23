//! Indavideo (Hungary): the embed player (`[embed.]indavideo.hu/player/video/<hash>`, the old
//! `assets.indavideo.hu/swf/player.swf?vID=<hash>`) through the player's data API: each MP4 rendition signed with its
//! per-height token. Video pages on the site's subdomains embed this player (the generic page scan finds it).

use super::common::{captures, media};
use crate::extract::util::{abs_url, date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result, Thumbnail};
use serde_json::Value;

const VALID: &str =
    r"^https?://(?:(?:embed\.)?indavideo\.hu/player/video/|assets\.indavideo\.hu/swf/player\.swf\?.*\b(?:v(?:ID|id))=)([\da-f]+)";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The video files with their tokens: (link, height).
fn files(video: &Value) -> Vec<(String, Option<u32>)> {
    let mut urls: Vec<String> = match &video["video_files"] {
        Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        Value::Object(o) => o.values().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    };
    urls.sort();
    urls.dedup();
    let filesh = video["filesh"].as_object().cloned().unwrap_or_default();
    let height_re = crate::extract::util::regex_cached(r"\.(\d{3,4})\.mp4(?:\?|$)").unwrap();
    let mut out = Vec::new();
    for u in urls {
        let mut height = height_re.captures(&u).and_then(|c| c[1].parse::<u32>().ok());
        if height.is_none() && filesh.len() == 1 {
            height = filesh.keys().next().and_then(|k| k.parse().ok());
        }
        let Some(token) = height.and_then(|h| filesh.get(&h.to_string())).and_then(|t| t.as_str()) else { continue };
        let sep = if u.contains('?') { "&" } else { "?" };
        out.push((format!("{u}{sep}token={token}"), height));
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let hash = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let d = http
        .get_json(&format!("https://amfphp.indavideo.hu/SYm0json.php/player.playerHandler.getVideoData/{hash}/?_={now}"), &[])
        .await?;
    let video = &d["data"];
    if !video.is_object() {
        return Err(ExtractError::unavailable("Indavideo: no such video"));
    }
    let formats: Vec<Format> = files(video)
        .into_iter()
        .map(|(u, h)| {
            let mut f = Format::http(&h.map(|h| format!("{h}p")).unwrap_or_else(|| "mp4".into()), &u, "mp4");
            f.height = h;
            f
        })
        .collect();
    if formats.is_empty() {
        if jstr(video, &["geo_lock"]).is_some_and(|g| g != "0") {
            return Err(ExtractError::new("GEO_BLOCKED", "Indavideo: this video plays only in Hungary (try --proxy)"));
        }
        return Err(ExtractError::unavailable("Indavideo: this video has no files"));
    }
    let id = jstr(video, &["id"]).unwrap_or(hash);
    let mut m = media(&id, &jstr(video, &["title"]).unwrap_or_else(|| id.clone()), "IndavideoEmbed", url, formats);
    m.description = jstr(video, &["description"]);
    m.uploader = jstr(video, &["user_name"]);
    m.uploader_id = jstr(video, &["user_id"]);
    // The upload time is given in Budapest summer time (CEST), as yt-dlp reads it.
    m.timestamp = jstr(video, &["date"]).and_then(|d| unix_from_iso(&format!("{}+02:00", d.replace(' ', "T"))));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = jnum(video, &["length"]);
    m.age_limit = jnum(video, &["age_limit"]).map(|n| n as u32);
    m.tags = video["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["title"])).collect();
    m.thumbnails = video["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str())
        .map(|t| Thumbnail { url: abs_url(t), width: None, height: None })
        .collect();
    m.thumbnail = m.thumbnails.first().map(|t| t.url.clone());
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_files() {
        assert_eq!(captures(VALID, "https://indavideo.hu/player/video/1bdc3c6d80/").unwrap()[1].as_deref(), Some("1bdc3c6d80"));
        assert!(matches("https://embed.indavideo.hu/player/video/1bdc3c6d80?autostart=1&hide=1"));
        assert!(matches("http://assets.indavideo.hu/swf/player.swf?v=fe25e500&vID=1bdc3c6d80&autostart=1"));
        assert!(!matches("https://indavideo.hu/video/Vicces_cica_1"));
        let v: Value = serde_json::from_str(
            r#"{"video_files":["https://x/a.360.mp4??&channel=main","https://x/a.720.mp4"],"filesh":{"360":"t3","720":"t7"}}"#,
        )
        .unwrap();
        let f = files(&v);
        assert_eq!(f, vec![("https://x/a.360.mp4??&channel=main&token=t3".into(), Some(360)), ("https://x/a.720.mp4?token=t7".into(), Some(720))]);
    }
}
