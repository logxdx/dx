//! CNBC video pages (`cnbc.com/video/YYYY/MM/DD/<slug>.html`), read from the page's `window.__s_data`: the clip
//! player's encodings (the HLS ladder, MP4 downloads, an MP3 of the audio, WebVTT captions).

use crate::extract::util::{date_from_unix, find_objects_with, host, jnum, json_after, jstr, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle, Thumbnail};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn matches(url: &str) -> bool {
    let p = path_parts(url);
    host(url) == "cnbc.com" && p.first().map(String::as_str) == Some("video") && p.last().is_some_and(|l| l.ends_with(".html"))
}

/// The clip player module's data.
fn clip_player(data: &Value) -> Option<&Value> {
    let mut mods = Vec::new();
    find_objects_with(data, "name", &mut mods);
    mods.into_iter().find(|m| jstr(m, &["name"]).as_deref() == Some("clipPlayer")).and_then(|m| m.get("data")).filter(|d| d.is_object())
}

fn abs(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u.to_string()
    }
}

fn formats_from(d: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let mut out: Vec<Format> = Vec::new();
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut encs: Vec<(String, String)> = d["encodings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((jstr(e, &["formatName"]).unwrap_or_default(), abs(&jstr(e, &["url"])?))))
        .collect();
    if let Some(p) = jstr(d, &["playbackURL"]) {
        encs.push(("HLS".into(), abs(&p)));
    }
    for (name, u) in encs {
        if !u.starts_with("http") || out.iter().any(|f| f.url == u) {
            continue;
        }
        let ext = url_ext(&u).unwrap_or_default();
        // `mpeg4_1100000_Download`: the nominal bit rate is the middle part.
        let tbr = name.split('_').nth(1).and_then(|b| b.parse::<f64>().ok()).map(|b| b / 1000.0).filter(|b| *b > 0.0);
        match ext.as_str() {
            "m3u8" => out.push(Format::hls("hls", &u)),
            "vtt" => subs.entry("en".into()).or_default().push(Subtitle { url: u, ext: "vtt".into(), name: None }),
            "mp3" => {
                let mut f = Format::http(&format!("mp3-{}", tbr.unwrap_or(0.0) as u64), &u, "mp3").audio_only("mp3");
                f.abr = tbr;
                f.tbr = tbr;
                out.push(f);
            }
            "mp4" => {
                let mut f = Format::http(&format!("mp4-{}", tbr.unwrap_or(0.0) as u64), &u, "mp4");
                f.tbr = tbr;
                out.push(f);
            }
            _ => {}
        }
    }
    (out, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let data = json_after(&html, "window.__s_data=").ok_or_else(|| ExtractError::parse("CNBC: no page data"))?;
    let d = clip_player(&data).ok_or_else(|| ExtractError::unavailable("CNBC: no video on this page"))?;
    let (formats, subtitles) = formats_from(d);
    if formats.is_empty() {
        return Err(if jstr(d, &["premium"]).as_deref() == Some("true") {
            ExtractError::login("CNBC: this is a CNBC Pro video; use --cookies from a subscribed account")
        } else {
            ExtractError::unavailable("CNBC: this video has no playable stream")
        });
    }
    let id = jstr(d, &["id"]).unwrap_or_else(|| path_parts(&page_url).last().cloned().unwrap_or_default());
    let ts = jstr(d, &["datePublished"]).or_else(|| jstr(d, &["uploadDate"])).and_then(|t| unix_from_iso(&t));
    let thumb = jstr(d, &["thumbnail"]);
    let authors: Vec<String> = d["author"].as_array().into_iter().flatten().filter_map(|a| jstr(a, &["name"])).collect();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(d, &["title"]).unwrap_or(id),
        extractor: "cnbc".into(),
        webpage_url: jstr(d, &["url"]).unwrap_or(page_url),
        description: jstr(d, &["description"]),
        uploader: (!authors.is_empty()).then(|| authors.join(", ")),
        channel: jstr(d, &["section", "title"]),
        duration: jnum(d, &["duration"]).filter(|x| *x > 0.0),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnails: thumb.clone().map(|url| vec![Thumbnail { url, width: None, height: None }]).unwrap_or_default(),
        thumbnail: thumb,
        formats,
        subtitles,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_player_encodings() {
        assert!(matches("https://www.cnbc.com/video/2026/12/22/2027-is-the-show-me-the-money-year-for-ai-morgan-stanley.html"));
        assert!(!matches("https://www.cnbc.com/2026/12/22/some-article.html"));
        let data = serde_json::json!({"page": {"page": {"layout": [{"columns": [{"modules": [{"name": "clipPlayer", "data": {
            "id": 108575875, "title": "AI", "duration": 312, "datePublished": "2026-12-22T01:42:20+0000",
            "playbackURL": "//cnbcawsmpvod.akamaized.net/out/v1/x/master.m3u8",
            "encodings": [
                {"formatName": "mpeg4_1_HLSMBRStreaming", "url": "https://cnbcawsmpvod.akamaized.net/out/v1/x/master.m3u8"},
                {"formatName": "mpeg4_1100000_Download", "url": "https://pdl/a_1M_720x405.mp4"},
                {"formatName": "mpeg3_128000_Download", "url": "https://pdl/a_128K.mp3"},
                {"formatName": "WebVTT_0_Download", "url": "https://pdl/a.vtt"}]}}]}]}]}}});
        let d = clip_player(&data).unwrap();
        let (f, s) = formats_from(d);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["hls", "mp4-1100", "mp3-128"]);
        assert!(f[2].is_audio_only());
        assert_eq!(s["en"].len(), 1);
    }
}
