//! Le Monde (`lemonde.fr/.../<slug>.html`, any `*.lemonde.fr`): a page whose player is a Digiteka (Ultimedia) video is
//! read from Ultimedia's player configuration (HLS and MP4); any other player in the page (YouTube, Dailymotion, ...)
//! is found by dx's generic page scan. Le Monde answers clients it takes for bots with a block page: BLOCKED.

use super::common::page;
use crate::extract::sites::generic;
use crate::extract::util::{date_from_unix, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

/// The one Ultimedia iframe id its player configuration accepts for any video (yt-dlp's `_IFRAME_MD_ID`).
const ULTIMEDIA_MDTK: &str = "01836272";

pub fn matches(url: &str) -> bool {
    let h = crate::extract::util::host(url);
    (h == "lemonde.fr" || h.ends_with(".lemonde.fr")) && path_parts(url).last().is_some_and(|l| l.ends_with(".html") && l.len() > 5)
}

/// The Digiteka video id in a `url: "//www.ultimedia.com/deliver/..."` player setting or iframe.
fn digiteka_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?:https?:)?//(?:www\.)?(?:digiteka\.net|ultimedia\.com)/(?:deliver/(?:generic|musique)(?:/[^/"']+)*/(?:src|article)|default/index/video(?:generic|music)/id)/([\d+a-z]+)"#).unwrap()
    });
    re.captures(html).map(|c| c[1].to_string())
}

fn digiteka_media(conf: &Value, id: &str, page_url: &str) -> Result<Media> {
    let v = &conf["video"];
    let mut formats = Vec::new();
    if let Some(h) = jstr(v, &["media_sources", "hls", "hls_auto"]).filter(|u| u.starts_with("http")) {
        formats.push(Format::hls("hls", &h));
    }
    for (fid, u) in v["media_sources"]["mp4"].as_object().into_iter().flatten() {
        let Some(u) = u.as_str().filter(|u| u.starts_with("http")) else { continue };
        let mut f = Format::http(fid, u, "mp4");
        f.height = fid.split_once('_').and_then(|(_, h)| h.parse().ok());
        formats.push(f);
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Digiteka: this video has no files"));
    }
    let ts = jnum(v, &["creationDate"]).map(|t| t as i64);
    Ok(Media {
        id: id.to_string(),
        title: jstr(v, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "lemonde".into(),
        webpage_url: page_url.to_string(),
        thumbnail: jstr(v, &["image"]),
        duration: jnum(v, &["duration"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader_id: jstr(v, &["ownerId"]),
        formats,
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page_url, html) = page(http, url, "Le Monde", &[]).await?;
    if let Some(id) = digiteka_id(&html) {
        let conf = http.get_json(&format!("https://www.ultimedia.com/player/getConf/{ULTIMEDIA_MDTK}/1/{id}"), &[]).await?;
        return Ok(Extracted::Video(digiteka_media(&conf, &id, &page_url)?));
    }
    generic::from_html(&page_url, &html)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_players() {
        assert!(matches("http://www.lemonde.fr/police-justice/video/2016/01/19/comprendre-l-affaire-bygmalion-en-cinq-minutes_4849702_1653578.html"));
        assert!(matches("http://redaction.actu.lemonde.fr/societe/video/2016/01/18/calais-debut-des-travaux-de-defrichement-dans-la-jungle_4849233_3224.html"));
        assert!(!matches("https://www.lemonde.fr/"));
        assert!(!matches("https://www.notlemonde.fr/x.html"));
        assert_eq!(digiteka_id(r#"url: "//www.ultimedia.com/deliver/generic/iframe/mdtk/01601930/zone/1/src/lqm3kl/autoplay/no""#).as_deref(), Some("lqm3kl"));
        assert_eq!(digiteka_id("https://www.ultimedia.com/default/index/videogeneric/id/3x5x55k").as_deref(), Some("3x5x55k"));
        let conf: Value = serde_json::from_str(r#"{"video":{"title":"T","duration":89,"creationDate":1760285363,"ownerId":"3pz33","media_sources":{"hls":{"hls_auto":"https://a/m.m3u8"},"mp4":{"mp4_720":"https://a/720.mp4","mp4_360":null}}}}"#).unwrap();
        let m = digiteka_media(&conf, "3x5x55k", "https://www.lemonde.fr/a.html").unwrap();
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].height, Some(720));
        assert_eq!(m.upload_date.as_deref(), Some("20251012"));
    }
}
