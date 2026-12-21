//! Pinterest video pins (`pinterest.<tld>/pin/<id>/`, `pin.it/<code>`) through the web app's pin resource: the MP4
//! and HLS renditions of a video pin or an idea (story) pin's video. A pin of an outside video is handed on.

use crate::extract::util::{date_from_unix, enc, host, jnum, jstr, ju64, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    host(url) == "pin.it" && path_parts(url).len() == 1 || pin_id(url).is_some()
}

fn pin_id(url: &str) -> Option<String> {
    let h = host(url);
    let base = h.split('.').skip_while(|p| *p != "pinterest").collect::<Vec<_>>();
    if base.first() != Some(&"pinterest") {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "pin")?;
    let id = p.get(i + 1)?.rsplit("--").next()?.to_string();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then_some(id)
}

fn formats_from(list: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for (key, v) in list.as_object().into_iter().flatten() {
        let Some(u) = jstr(v, &["url"]) else { continue };
        if out.iter().any(|f| f.url == u) {
            continue;
        }
        let mut f = if key.contains("HLS") || u.contains(".m3u8") { Format::hls(&key.to_ascii_lowercase(), &u) } else { Format::http(&key.to_ascii_lowercase(), &u, "mp4") };
        if f.protocol == crate::extract::Protocol::Https {
            f.width = ju64(v, &["width"]).map(|x| x as u32);
            f.height = ju64(v, &["height"]).map(|x| x as u32);
        }
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let url = if host(url) == "pin.it" { http.probe(url, &[]).await?.0 } else { url.to_string() };
    let id = pin_id(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let data = format!(r#"{{"options":{{"field_set_key":"unauth_react_main_pin","id":"{id}"}}}}"#);
    let d = http
        .get_json(
            &format!("https://www.pinterest.com/resource/PinResource/get/?data={}", enc(&data)),
            &[("X-Pinterest-PWS-Handler", "www/[username].js"), ("Accept", "application/json")],
        )
        .await?;
    let pin = d.pointer("/resource_response/data").filter(|p| p.is_object()).ok_or_else(|| ExtractError::unavailable("Pinterest: pin not found"))?;
    let mut formats = formats_from(&pin["videos"]["video_list"]);
    let mut duration = pin["videos"]["video_list"].as_object().and_then(|m| m.values().find_map(|v| jnum(v, &["duration"])));
    if formats.is_empty() {
        for page in pin.pointer("/story_pin_data/pages").and_then(Value::as_array).into_iter().flatten() {
            for b in page["blocks"].as_array().into_iter().flatten() {
                if b["video"]["video_list"].is_object() && formats.is_empty() {
                    formats = formats_from(&b["video"]["video_list"]);
                    duration = b["video"]["video_list"].as_object().and_then(|m| m.values().find_map(|v| jnum(v, &["duration"])));
                }
            }
        }
    }
    if formats.is_empty() {
        if let Some(src) = jstr(pin, &["embed", "src"]) {
            return Ok(Extracted::Url { url: src });
        }
        return Err(ExtractError::unavailable("this Pinterest pin has no video"));
    }
    let thumbs: Vec<Thumbnail> = pin["images"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, i)| Some(Thumbnail { url: jstr(i, &["url"])?, width: ju64(i, &["width"]).map(|x| x as u32), height: ju64(i, &["height"]).map(|x| x as u32) }))
        .collect();
    let ts = jstr(pin, &["created_at"]).and_then(|t| parse_rfc2822(&t));
    let title = jstr(pin, &["title"])
        .filter(|t| !t.trim().is_empty())
        .or_else(|| jstr(pin, &["grid_title"]).filter(|t| !t.trim().is_empty()))
        .or_else(|| jstr(pin, &["description"]).and_then(|d| crate::extract::util::title_from_text(&d, 80)))
        .unwrap_or_else(|| format!("Pin {id}"));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title,
        extractor: "pinterest".into(),
        webpage_url: format!("https://www.pinterest.com/pin/{id}/"),
        description: jstr(pin, &["description"]).filter(|d| !d.trim().is_empty()),
        uploader: jstr(pin, &["closeup_attribution", "full_name"]).or_else(|| jstr(pin, &["pinner", "full_name"])),
        uploader_id: jstr(pin, &["closeup_attribution", "id"]).or_else(|| jstr(pin, &["pinner", "id"])),
        duration: duration.map(|ms| ms / 1000.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        like_count: ju64(pin, &["reaction_counts", "1"]),
        thumbnail: thumbs.iter().max_by_key(|t| t.width.unwrap_or(0)).map(|t| t.url.clone()),
        thumbnails: thumbs,
        formats,
        ..Default::default()
    }))
}

/// Seconds since 1970 of `Thu, 25 Jun 2020 08:27:02 +0000`.
fn parse_rfc2822(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split_whitespace().collect();
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let m = months.iter().position(|x| Some(x) == p.get(2))? + 1;
    let tz = p.get(5).map(|z| format!("{}:{}", &z[..3], &z[3..])).unwrap_or_else(|| "Z".into());
    crate::extract::util::unix_from_iso(&format!("{}-{m:02}-{:02}T{}{}", p.get(3)?, p.get(1)?.parse::<u32>().ok()?, p.get(4)?, tz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_and_dates() {
        assert_eq!(pin_id("https://www.pinterest.com/pin/664281013778109217/").as_deref(), Some("664281013778109217"));
        assert_eq!(pin_id("https://in.pinterest.com/pin/some-title--1084663891475263837/").as_deref(), Some("1084663891475263837"));
        assert_eq!(pin_id("https://www.pinterest.co.uk/pin/664281013778109217").as_deref(), Some("664281013778109217"));
        assert_eq!(pin_id("https://www.pinterest.com/someone/boards/"), None);
        assert!(matches("https://pin.it/3MvKZdl"));
        assert_eq!(parse_rfc2822("Thu, 25 Jun 2020 08:27:02 +0000"), Some(1593073622));
        let l = serde_json::json!({"V_720P":{"url":"https://v/720p/a.mp4","width":1080,"height":1920},"V_HLSV4":{"url":"https://v/hls/a.m3u8"},"V_HLSV3_MOBILE":{"url":"https://v/hls/a.m3u8"}});
        assert_eq!(formats_from(&l).len(), 2);
    }
}
