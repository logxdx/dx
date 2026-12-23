//! ABC Owned Television Stations: story pages of the eight stations' sites (`abc7news.com/<...>/<id>/`, abc7.com,
//! abc7ny.com, abc7chicago.com, abc11.com, abc13.com, abc30.com, 6abc.com) through the stations' content API
//! (`api.abcotvs.com/v2/content`), and the clips site (`clips.abcotvs.com/<station>/video/<id>`).

use super::common::{get_status, re, set_time};
use crate::extract::util::{jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

/// (station call sign, display id, story id) of a station link.
fn story(url: &str) -> Option<(&'static str, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(abc(?:7(?:news|ny|chicago)?|11|13|30)|6abc)\.com(?:(?:/[^/?#]+)*/([^/?#]+))?/(\d+)(?:[/?#]|$)").captures(url)?;
    let station = match &c[1] {
        "6abc" => "wpvi",
        "abc11" => "wtvd",
        "abc13" => "ktrk",
        "abc30" => "kfsn",
        "abc7" => "kabc",
        "abc7chicago" => "wls",
        "abc7news" => "kgo",
        "abc7ny" => "wabc",
        _ => return None,
    };
    let id = c[3].to_string();
    Some((station, c.get(2).map(|m| m.as_str().to_string()).unwrap_or_else(|| id.clone()), id))
}

fn clip_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://clips\.abcotvs\.com/(?:[^/?#]+/)*video/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    story(url).is_some() || clip_id(url).is_some()
}

/// A number given as a number or a string.
fn num(v: &Value, k: &str) -> Option<f64> {
    jnum(v, &[k]).or_else(|| jstr(v, &[k]).and_then(|s| s.parse().ok()))
}

fn strip_query(u: &str) -> &str {
    u.split('?').next().unwrap_or(u)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(id) = clip_id(url) {
        let v = http.get_json(&format!("https://clips.abcotvs.com/vogo/video/getByIds?ids={id}"), &[]).await?;
        let d = v["results"].as_array().and_then(|a| a.first()).ok_or_else(|| ExtractError::unavailable("ABC OTV clips: clip not found"))?;
        let src = jstr(d, &["videoURL"]).ok_or_else(|| ExtractError::unavailable("ABC OTV clips: no stream for this clip"))?;
        let mut m = Media {
            id: id.clone(),
            title: jstr(d, &["title"]).unwrap_or_else(|| id.clone()),
            extractor: "abcotvs:clips".into(),
            webpage_url: url.into(),
            description: jstr(d, &["description"]),
            duration: num(d, "duration"),
            formats: vec![Format::hls("hls", strip_query(&src))],
            ..Default::default()
        };
        set_time(&mut m, num(d, "pubDate").map(|t| t as i64));
        return Ok(Extracted::Video(m));
    }
    let (station, _display, id) = story(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://api.abcotvs.com/v2/content?id={id}&key=otv.web.{station}.story&station={station}");
    let data = http.get_json(&api, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("ABC OTV: story not found"),
        _ => e,
    })?;
    let data = &data["data"];
    let video = if data["featuredMedia"]["video"].is_object() { &data["featuredMedia"]["video"] } else { data };
    let mut formats = Vec::new();
    if let Some(m3u8) = jstr(video, &["m3u8"]).filter(|u| u.starts_with("http")) {
        // Older stories' Uplynk manifests are gone while their MP4 still plays (yt-dlp drops such a manifest too).
        let m3u8 = strip_query(&m3u8);
        if matches!(get_status(http, m3u8, &[]).await, Ok((200, _, body)) if body.starts_with("#EXTM3U")) {
            formats.push(Format::hls("hls", m3u8));
        }
    }
    if let Some(mp4) = jstr(video, &["mp4"]).filter(|u| u.starts_with("http")) {
        let mut f = Format::http("https", &mp4, "mp4");
        f.abr = Some(128.0);
        f.width = Some(640);
        f.height = Some(360);
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("ABC OTV: this story has no video"));
    }
    let vid = jstr(video, &["id"]).or_else(|| jstr(video, &["publishedKey"])).or_else(|| num(video, "id").map(|n| (n as u64).to_string())).unwrap_or_else(|| id.clone());
    let mut m = Media {
        id: vid.clone(),
        title: jstr(video, &["title"]).or_else(|| jstr(video, &["linkText"])).unwrap_or(vid),
        extractor: "abcotvs".into(),
        webpage_url: url.into(),
        description: jstr(video, &["description"]).or_else(|| jstr(video, &["caption"])).or_else(|| jstr(video, &["meta", "description"])),
        thumbnail: jstr(video, &["image", "source"]).or_else(|| jstr(video, &["image", "url"])),
        formats,
        ..Default::default()
    };
    set_time(&mut m, num(video, "date").map(|t| t as i64));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let (st, display, id) = story("http://abc7news.com/entertainment/east-bay-museum-celebrates-vintage-synthesizers/472581/").unwrap();
        assert_eq!((st, display.as_str(), id.as_str()), ("kgo", "east-bay-museum-celebrates-vintage-synthesizers", "472581"));
        let (st, display, id) = story("http://abc7news.com/472581").unwrap();
        assert_eq!((st, display.as_str(), id.as_str()), ("kgo", "472581", "472581"));
        assert_eq!(story("https://6abc.com/man-75-killed-after-being-struck-by-vehicle-in-chester/5725182/").unwrap().0, "wpvi");
        assert!(!matches("https://abc7news.com/weather/"));
        assert!(!matches("https://abc7news.com/tag/abc123"));
        assert_eq!(clip_id("https://clips.abcotvs.com/kabc/video/214814").as_deref(), Some("214814"));
        assert_eq!(strip_query("https://content.uplynk.com/ext/x/y.m3u8?a"), "https://content.uplynk.com/ext/x/y.m3u8");
    }
}
