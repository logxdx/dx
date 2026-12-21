//! TED talks (`ted.com/talks/<slug>`, `embed.ted.com/talks/<slug>`), read from the talk page's Next.js data: the HLS
//! ladder (with subtitles) and the MP4 download. A talk TED only hosts on YouTube is handed to the YouTube extractor.

use crate::extract::util::{date_from_unix, host, jnum, json_after_re, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn slug(url: &str) -> Option<String> {
    if !matches!(host(url).as_str(), "ted.com" | "embed.ted.com" | "embed-ssl.ted.com") {
        return None;
    }
    let p = path_parts(url);
    if p.first().map(String::as_str) != Some("talks") {
        return None;
    }
    // `/talks/lang/<lang>/<slug>` is the old form.
    let s = if p.get(1).map(String::as_str) == Some("lang") { p.get(3) } else { p.get(1) }?;
    let s = s.trim_end_matches(".html").to_string();
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then_some(s)
}

/// The talk's player data (an object, or older pages' JSON string).
fn player_data(video: &Value) -> Value {
    match video.get("playerData").or_else(|| video.get("videoPlayerData")) {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => Value::Null,
    }
}

fn formats_from(pd: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(u) = jstr(pd, &["resources", "hls", "stream"]) {
        out.push(Format::hls("hls", &u));
    }
    for r in pd["resources"]["h264"].as_array().into_iter().flatten() {
        let Some(u) = jstr(r, &["file"]) else { continue };
        let br = jnum(r, &["bitrate"]);
        let mut f = Format::http(&format!("h264-{}k", br.unwrap_or(0.0) as u64), &u, "mp4");
        f.tbr = br;
        out.push(f);
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let s = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = http.get_text(&format!("https://www.ted.com/talks/{s}"), &[]).await?;
    static NEXT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let marker = NEXT.get_or_init(|| regex::Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap());
    let next = json_after_re(&html, marker).ok_or_else(|| ExtractError::parse("TED: no talk data in the page"))?;
    let video = next.pointer("/props/pageProps/videoData").cloned().ok_or_else(|| ExtractError::unavailable("TED: talk not found"))?;
    let pd = player_data(&video);
    let formats = formats_from(&pd);
    if formats.is_empty() {
        // Talks from partners are only on YouTube (or another host).
        if jstr(&pd, &["external", "service"]).is_some_and(|s| s.eq_ignore_ascii_case("youtube")) {
            if let Some(code) = jstr(&pd, &["external", "code"]) {
                return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={code}") });
            }
        }
        if let Some(u) = jstr(&pd, &["external", "uri"]) {
            return Ok(Extracted::Url { url: u });
        }
        return Err(ExtractError::unavailable("TED has no video for this talk"));
    }
    let id = jstr(&video, &["id"]).unwrap_or(s.clone());
    let ts = jnum(&pd, &["published"]).map(|t| t as i64);
    let thumb = jstr(&pd, &["thumb"]).map(|t| t.split('?').next().unwrap_or(&t).to_string());
    let speaker = jstr(&video, &["presenterDisplayName"]).or_else(|| jstr(&pd, &["speaker"]));
    let title = jstr(&video, &["title"]).or_else(|| jstr(&pd, &["title"])).unwrap_or(s.clone());
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "ted".into(),
        webpage_url: jstr(&pd, &["canonical"]).unwrap_or(page_url),
        description: jstr(&video, &["description"]),
        uploader: speaker,
        duration: jnum(&video, &["duration"]).or_else(|| jnum(&pd, &["duration"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        view_count: jnum(&video, &["viewedCount"]).map(|x| x as u64),
        tags: jstr(&pd, &["targeting", "tag"]).map(|t| t.split(',').map(str::to_string).filter(|t| !t.is_empty()).collect()).unwrap_or_default(),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_player_data() {
        assert_eq!(slug("https://www.ted.com/talks/candace_parker_how_to_find_the_joy").as_deref(), Some("candace_parker_how_to_find_the_joy"));
        assert_eq!(slug("https://embed.ted.com/talks/lang/en/margaret_heffernan_the_dangers_of_willful_blindness.html").as_deref(), Some("margaret_heffernan_the_dangers_of_willful_blindness"));
        assert_eq!(slug("https://www.ted.com/playlists/1/x"), None);
        let v = serde_json::json!({"playerData": r#"{"resources":{"hls":{"stream":"https://hls.ted.com/m.m3u8"},"h264":[{"bitrate":1200,"file":"https://py.tedcdn.com/a-1200k.mp4"}]}}"#});
        let f = formats_from(&player_data(&v));
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "h264-1200k"]);
    }
}
