//! Blogger video embeds (`blogger.com/video.g?token=...`, the iframe blogspot posts use): the player page's data
//! (`data-p`, with a YouTube-style `streamingData` of progressive files), or the older `VIDEO_CONFIG` script.

use crate::extract::util::{codecs_from_mime, host, html_unescape, jnum, json_after, jstr, ju64, mime_ext, query_param};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    host(url) == "blogger.com" && url::Url::parse(url).is_ok_and(|u| u.path() == "/video.g") && query_param(url, "token").is_some_and(|t| !t.is_empty())
}

/// Every string anywhere inside `v`.
fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(m) => m.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// The player data in the page's `data-p="%.@.<array items>"` attribute.
fn player_data(html: &str) -> Option<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-p="%\.@\.([^"]*)""#).unwrap());
    // `%.@.` stands for the array's opening bracket; the closing one is in the attribute.
    re.captures_iter(html).find_map(|c| {
        let body = html_unescape(&c[1]);
        serde_json::from_str::<Value>(&format!("[{body}")).or_else(|_| serde_json::from_str::<Value>(&format!("[{body}]"))).ok()
    })
}

struct Info {
    id: Option<String>,
    thumbnail: Option<String>,
    duration: Option<f64>,
    formats: Vec<Format>,
}

fn format_from_stream(s: &Value) -> Option<Format> {
    let url = jstr(s, &["url"]).or_else(|| jstr(s, &["play_url"]))?;
    let mime = jstr(s, &["mimeType"]).or_else(|| query_param(&url, "mime")).unwrap_or_default();
    let ext = mime_ext(&mime).unwrap_or("mp4");
    let ext = if mime.starts_with("video/3gpp") { "3gp" } else { ext };
    let id = jstr(s, &["itag"]).or_else(|| jstr(s, &["format_id"])).or_else(|| query_param(&url, "itag")).unwrap_or_else(|| ext.to_string());
    let mut f = Format::http(&id, &url, ext);
    let (v, a) = codecs_from_mime(&mime);
    f.vcodec = v;
    f.acodec = a;
    f.width = ju64(s, &["width"]).map(|x| x as u32);
    f.height = ju64(s, &["height"]).map(|x| x as u32);
    f.fps = jnum(s, &["fps"]);
    f.tbr = jnum(s, &["bitrate"]).map(|b| b / 1000.0);
    f.filesize = ju64(s, &["contentLength"]);
    f.format_note = jstr(s, &["qualityLabel"]);
    Some(f)
}

fn from_player_data(pd: &Value) -> Option<Info> {
    let mut all = Vec::new();
    strings(pd, &mut all);
    // The YouTube-style player response, as a JSON string inside the array.
    let sd = all.iter().find(|s| s.starts_with("{\"streamingData\"")).and_then(|s| serde_json::from_str::<Value>(s).ok());
    let mut formats: Vec<Format> = sd.as_ref().map(|sd| sd["streamingData"]["formats"].as_array().into_iter().flatten().filter_map(format_from_stream).collect()).unwrap_or_default();
    if formats.is_empty() {
        // `[[url, [itag]], ...]` in the plain array.
        formats = all
            .iter()
            .filter(|s| s.contains("googlevideo.com/videoplayback"))
            .filter_map(|u| format_from_stream(&serde_json::json!({"url": u})))
            .collect();
    }
    if formats.is_empty() {
        return None;
    }
    let duration = sd
        .as_ref()
        .and_then(|sd| sd["streamingData"]["formats"].as_array()?.iter().find_map(|f| jnum(f, &["approxDurationMs"])))
        .map(|ms| ms / 1000.0);
    Some(Info {
        id: all.iter().find(|s| s.starts_with("BLOGGER-video-")).map(|s| s.to_string()),
        thumbnail: all.iter().find(|s| s.contains("ytimg.com/")).map(|s| s.to_string()),
        duration,
        formats,
    })
}

/// The older page: `var VIDEO_CONFIG = {...}` with `streams[].play_url`.
fn from_video_config(html: &str) -> Option<Info> {
    let cfg = json_after(html, "VIDEO_CONFIG =").or_else(|| json_after(html, "VIDEO_CONFIG="))?;
    let streams = cfg["streams"].as_array()?;
    let formats: Vec<Format> = streams.iter().filter_map(format_from_stream).collect();
    let duration = streams.first().and_then(|s| jstr(s, &["play_url"])).and_then(|u| query_param(&u, "dur")).and_then(|d| d.parse().ok());
    (!formats.is_empty()).then(|| Info { id: jstr(&cfg, &["iframe_id"]), thumbnail: jstr(&cfg, &["thumbnail"]), duration, formats })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let token = query_param(url, "token").ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let info = player_data(&html)
        .as_ref()
        .and_then(from_player_data)
        .or_else(|| from_video_config(&html))
        .ok_or_else(|| ExtractError::unavailable("Blogger: no video in this player (removed, or private)"))?;
    let id = info.id.unwrap_or(token);
    Ok(Extracted::Video(Media {
        title: id.clone(),
        id,
        extractor: "blogger.com".into(),
        webpage_url: url.to_string(),
        thumbnail: info.thumbnail,
        duration: info.duration,
        formats: info.formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_player_data() {
        assert!(matches("https://www.blogger.com/video.g?token=AD6v5dzEe9hfcARr5Hlq1WTkYy6t-fXH3BBahVhGvVHe5szdEUBEloSEDSTA8"));
        assert!(!matches("https://www.blogger.com/about"));
        assert!(!matches("https://www.blogger.com/video.g"));
        let sd = r#"{\"streamingData\":{\"formats\":[{\"itag\":18,\"url\":\"https://rr1.googlevideo.com/videoplayback?itag=18\",\"mimeType\":\"video/mp4; codecs=\\\"avc1.42001E, mp4a.40.2\\\"\",\"bitrate\":320611,\"width\":480,\"height\":360,\"contentLength\":\"3045810\",\"approxDurationMs\":\"76068\"}]}}"#;
        let attr = format!(
            r#"x<c-wiz data-p="%.@.null,&quot;https://www.blogger.com/video.g?token=AB&quot;,[1,null,[[&quot;https://rr1.googlevideo.com/videoplayback?itag=18&quot;,[18]]]],&quot;https://i9.ytimg.com/vi_blogger/x/1.jpg&quot;,&quot;BLOGGER-video-3c740e3a49197e16-796&quot;,&quot;{}&quot;]">"#,
            sd.replace('"', "&quot;")
        );
        let pd = player_data(&attr).expect("player data");
        let info = from_player_data(&pd).expect("info");
        assert_eq!(info.id.as_deref(), Some("BLOGGER-video-3c740e3a49197e16-796"));
        assert_eq!(info.duration, Some(76.068));
        assert_eq!(info.formats.len(), 1);
        let f = &info.formats[0];
        assert_eq!((f.format_id.as_str(), f.ext.as_str(), f.height, f.filesize), ("18", "mp4", Some(360), Some(3045810)));
        assert_eq!(f.vcodec.as_deref(), Some("avc1.42001E"));
        assert!(info.thumbnail.unwrap().contains("ytimg.com"));
    }
}
