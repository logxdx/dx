//! Expressen and Dagens industri video (`expressen.se/tv/<section>/<slug>/`, `expressen.se/nyheter/...`, the
//! `tvspelare/video/` and `videoplayer/embed/` player links, `di.se/...`): the player's `data-article-data` (stream) and
//! `data-video-tracking-info` (id, title, duration, date) attributes.

use super::common::page;
use crate::extract::util::{date_from_unix, html_unescape, jnum, jstr, path_parts, unix_from_iso, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

fn display_id(url: &str) -> Option<String> {
    if !matches!(crate::extract::util::host(url).as_str(), "expressen.se" | "di.se") {
        return None;
    }
    let p = path_parts(url);
    let rest: &[String] = match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["tvspelare", "video", ..] | ["videoplayer", "embed", ..] | ["video-player", "embed", ..] => &p[2..],
        _ => &p[..],
    };
    if rest.len() < 2 || !matches!(rest[0].as_str(), "tv" | "nyheter") {
        return None;
    }
    rest.last().cloned()
}

/// A `data-<name>="<JSON>"` attribute of the page.
fn data_attr(html: &str, name: &str) -> Option<Value> {
    let re = Regex::new(&format!(r#"data-{}=(["'])"#, regex::escape(name))).ok()?;
    let m = re.captures(html)?;
    let q = m.get(1)?.as_str();
    let start = m.get(0)?.end();
    let end = html[start..].find(q)? + start;
    serde_json::from_str(&html_unescape(&html[start..end])).ok()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let display = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (page_url, html) = page(http, url, "Expressen", &[]).await?;
    let info = data_attr(&html, "video-tracking-info").ok_or_else(|| ExtractError::unavailable("Expressen: no video on this page"))?;
    let data = data_attr(&html, "article-data").unwrap_or(Value::Null);
    let stream = jstr(&data, &["stream"]).ok_or_else(|| ExtractError::unavailable("Expressen: this video has no stream"))?;
    let formats = if url_ext(&stream).as_deref() == Some("m3u8") {
        vec![Format::hls("hls", &stream)]
    } else {
        vec![Format::http("http", &stream, &url_ext(&stream).unwrap_or_else(|| "mp4".into()))]
    };
    let id = jstr(&info, &["contentId"]).unwrap_or(display);
    let timestamp = jstr(&info, &["publishDate"]).and_then(|t| unix_from_iso(&t));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(&info, &["titleRaw"]).or_else(|| jstr(&data, &["title"])).or_else(|| jstr(&info, &["title"])).unwrap_or(id),
        extractor: "expressen".into(),
        webpage_url: page_url,
        description: jstr(&info, &["descriptionRaw"]),
        thumbnail: jstr(&info, &["socialMediaImage"]).or_else(|| jstr(&data, &["image"])),
        duration: jnum(&info, &["videoTotalSecondsDuration"]).or_else(|| jnum(&data, &["totalSecondsDuration"])),
        is_live: data["isLive"].as_bool(),
        timestamp,
        upload_date: timestamp.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            display_id("https://www.expressen.se/tv/ledare/ledarsnack/ledarsnack-om-arbetslosheten-bland-kvinnor-i-speciellt-utsatta-omraden/").as_deref(),
            Some("ledarsnack-om-arbetslosheten-bland-kvinnor-i-speciellt-utsatta-omraden")
        );
        assert!(display_id("https://www.expressen.se/tvspelare/video/tv/ditv/ekonomistudion/experterna-har-ar-fragorna-som-avgor-valet/?embed=true&partnerId=di").is_some());
        assert!(display_id("https://www.di.se/videoplayer/embed/tv/ditv/borsmorgon/implantica-rusar-70--under-borspremiaren-hor-styrelsemedlemmen/?embed=true").is_some());
        assert!(display_id("https://www.expressen.se/video-player/embed/tv/nyheter/ekero-fodda-olof-gustafsson-forvaltar-knarkbaronen-pablo-escobars-namn").is_some());
        assert_eq!(display_id("https://www.expressen.se/nyheter/efter-egna-telefonbluffen-escobar-stammer-klarna/").as_deref(), Some("efter-egna-telefonbluffen-escobar-stammer-klarna"));
        assert!(display_id("https://www.expressen.se/sport/x/").is_none());
        assert!(display_id("https://www.expressen.se/tv/").is_none());
    }

    #[test]
    fn data_attributes() {
        let html = r#"<figure data-article-data="{&quot;stream&quot;:&quot;https://a/playlist.m3u8&quot;,&quot;title&quot;:&quot;T&quot;}" data-video-tracking-info='{"contentId":"ba90f5a9","videoTotalSecondsDuration":788}'>"#;
        assert_eq!(jstr(&data_attr(html, "article-data").unwrap(), &["stream"]).as_deref(), Some("https://a/playlist.m3u8"));
        assert_eq!(jstr(&data_attr(html, "video-tracking-info").unwrap(), &["contentId"]).as_deref(), Some("ba90f5a9"));
    }
}
