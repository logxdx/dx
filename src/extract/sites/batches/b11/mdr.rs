//! MDR (`mdr.de/.../video-<id>.html`, `audio-<id>.html`): the ARD player embedded in the page (its media
//! collection lists the MP4 renditions, the HLS ladder and the subtitles), or on older pages the player's
//! `-avCustom.xml` asset list. MDR removes its clips after a while; programmes cleared only for Germany answer
//! GEO_BLOCKED from elsewhere.

use super::common::{ard_players_result, search};
use crate::extract::util::{host, meta, parse_duration, path_parts, unix_from_iso, url_ext, url_join, date_from_unix};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;

fn page_id(url: &str) -> Option<String> {
    if host(url) != "mdr.de" {
        return None;
    }
    let p = path_parts(url);
    if p.len() < 2 {
        return None;
    }
    let last = p.last()?.strip_suffix(".html")?;
    let last = last.rsplit(',').next().unwrap_or(last);
    let c = Regex::new(r"^[a-z-]+-?(\d+)(?:_.+?)?$").unwrap().captures(last)?;
    Some(c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    page_id(url).is_some()
}

fn xtext(node: roxmltree::Node, name: &str) -> Option<String> {
    node.children().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// Formats and metadata from the legacy `-avCustom.xml` asset list.
fn from_xml(xml: &str, id: &str, url: &str) -> Option<Media> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let root = doc.root_element();
    let broadcast = root.children().find(|c| c.has_tag_name("broadcast"));
    let title = xtext(root, "title").or_else(|| broadcast.and_then(|b| xtext(b, "broadcastName")))?;
    let audio = xtext(root, "type").as_deref() == Some("audio");
    let mut formats: Vec<Format> = Vec::new();
    let assets = root.children().find(|c| c.has_tag_name("assets"));
    for asset in assets.iter().flat_map(|a| a.children().filter(|c| c.has_tag_name("asset"))) {
        for source in ["download", "progressiveDownload", "dynamicHttpStreamingRedirector", "adaptiveHttpStreamingRedirector"] {
            let Some(u) = xtext(asset, &format!("{source}Url")).filter(|u| u.starts_with("http")) else { continue };
            if formats.iter().any(|f| f.url == u) {
                continue;
            }
            let ext = url_ext(&u).unwrap_or_default();
            if ext == "m3u8" {
                formats.push(Format::hls("HLS", &u));
            } else if ext != "f4m" {
                let vbr = xtext(asset, "bitrateVideo").and_then(|b| b.parse::<f64>().ok()).map(|b| b / 1000.0);
                let abr = xtext(asset, "bitrateAudio").and_then(|b| b.parse::<f64>().ok()).map(|b| b / 1000.0);
                let media_type = xtext(asset, "mediaType").unwrap_or_else(|| "MP4".into());
                let fid = match vbr.or(abr) {
                    Some(b) => format!("{media_type}-{}", b as u64),
                    None => media_type,
                };
                let mut f = Format::http(&fid, &u, if ext.is_empty() { "mp4" } else { &ext });
                f.filesize = xtext(asset, "fileSize").and_then(|s| s.parse().ok());
                f.abr = abr;
                f.tbr = vbr.map(|v| v + abr.unwrap_or(0.0));
                if vbr.is_some() {
                    f.width = xtext(asset, "frameWidth").and_then(|s| s.parse().ok());
                    f.height = xtext(asset, "frameHeight").and_then(|s| s.parse().ok());
                }
                if audio {
                    f = f.audio_only(if ext == "mp3" { "mp3" } else { "aac" });
                }
                formats.push(f);
            }
        }
    }
    let ts = broadcast.and_then(|b| ["broadcastDate", "broadcastStartDate", "broadcastEndDate"].iter().find_map(|k| xtext(b, k))).and_then(|d| unix_from_iso(&d));
    Some(Media {
        id: id.to_string(),
        title,
        extractor: "MDR".into(),
        webpage_url: url.to_string(),
        description: broadcast.and_then(|b| xtext(b, "broadcastDescription")),
        uploader: xtext(root, "rights"),
        duration: xtext(root, "duration").and_then(|d| parse_duration(&d)),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = page_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("MDR: this clip is no longer online (MDR removes its videos after a while)")
        } else {
            e
        }
    })?;
    let title = meta(&html, &["og:title", "twitter:title"]);
    if let Some(r) = ard_players_result(&html, url, &id, "MDR", title) {
        if let Extracted::Video(m) = &r {
            // Germany-only files are refused (403) elsewhere.
            if let Some(f) = m.formats.iter().find(|f| f.url.contains("/de/") && f.protocol == crate::extract::Protocol::Https) {
                if let Err(e) = http.probe(&f.url, &[("Range", "bytes=0-0")]).await {
                    if e.code == "HTTP_FORBIDDEN" {
                        return Err(ExtractError::new("GEO_BLOCKED", "MDR: this programme plays only in Germany (try --proxy)"));
                    }
                }
            }
        }
        return Ok(r);
    }
    let data_url = search(&html, &[r#"(?:dataURL|playerXml(?:["'])?)\s*:\s*["']([^"']+?-avCustom\.xml)["']"#])
        .map(|u| u.replace("\\/", "/"))
        .ok_or_else(|| ExtractError::unavailable("MDR: no video or audio on this page"))?;
    let (_, xml) = http.get_text(&url_join(&final_url, &data_url), &[]).await?;
    let m = from_xml(&xml, &id, url).ok_or_else(|| ExtractError::parse("MDR: unreadable asset list"))?;
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("MDR: no streams for this clip"));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_xml() {
        assert_eq!(page_id("http://www.mdr.de/fakt/video189002.html").as_deref(), Some("189002"));
        assert_eq!(page_id("http://www.mdr.de/kultur/audio1312272_zc-15948bad_zs-86171fdd.html").as_deref(), Some("1312272"));
        assert_eq!(page_id("http://www.mdr.de/mediathek/mdr-videos/a/video-1334.html").as_deref(), Some("1334"));
        assert_eq!(page_id("http://www.mdr.de/kultur/videos-und-audios/audio-radio/operation-mindfuck-robert-wilson100.html").as_deref(), Some("100"));
        assert_eq!(page_id("https://www.mdr.de/nachrichten/app-aktuell/openai-ki-modell-abbruch-ziel-kreativ-,video-akt-2542.html").as_deref(), Some("2542"));
        assert!(page_id("https://www.mdr.de/nachrichten/index.html").is_none());
        let xml = "<avDocument><title>Feuilleton</title><type>audio</type><duration>00:04:10</duration><rights>MDR</rights>\
            <broadcast><broadcastDate>2015-10-30T10:00:00+01:00</broadcastDate></broadcast><assets><asset><mediaType>MP3</mediaType>\
            <bitrateAudio>128000</bitrateAudio><progressiveDownloadUrl>https://x/a.mp3</progressiveDownloadUrl></asset></assets></avDocument>";
        let m = from_xml(xml, "1312272", "https://x/").unwrap();
        assert_eq!((m.title.as_str(), m.duration, m.formats[0].format_id.as_str()), ("Feuilleton", Some(250.0), "MP3-128"));
        assert_eq!((m.formats[0].vcodec.as_deref(), m.upload_date.as_deref()), (Some("none"), Some("20151030")));
    }
}
