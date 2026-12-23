//! UR Play / UR Skola (`urplay.se/program/<id>-<slug>`, `urskola.se/Produkter/<id>-<slug>`), Sweden's educational
//! broadcaster: the streaming config API names the program's HLS (and DASH) manifest; the program page's JSON-LD
//! gives title, description, duration and date. Programs limited to Sweden answer GEO_BLOCKED from elsewhere. The
//! page itself may answer with a Cloudflare check; the media still works then, titled from the link's slug.

use super::common::re;
use crate::extract::util::{date_from_unix, json_ld, jstr, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn parse_url(url: &str) -> Option<(String, Option<String>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?ur(?:play|skola)\.se/(?:program|Produkter)/([0-9]+)(?:-([^/?#]+))?").captures(url)?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

/// `en-foralders-dagbok` as `En foralders dagbok`.
fn title_from_slug(slug: &str) -> String {
    let s = slug.replace('-', " ");
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, slug) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page = url.replace("skola.se/Produkter", "play.se/program");
    let html = http.get_text(&page, &[]).await.map(|r| r.1).unwrap_or_default();
    let ld = json_ld(&html).into_iter().find(|v| v["@type"].as_str() == Some("VideoObject")).unwrap_or_default();
    let (status, src) = http.get_json_status(&format!("https://media-api.urplay.se/config-streaming/v1/urplay/sources/{id}"), &[]).await?;
    if status == 403 {
        let msg = jstr(&src, &["message"]).unwrap_or_default();
        if msg.to_lowercase().contains("sweden") {
            return Err(ExtractError::new("GEO_BLOCKED", format!("UR Play: {msg}")));
        }
        return Err(ExtractError::new("HTTP_FORBIDDEN", format!("UR Play: {msg}")));
    }
    let hls = jstr(&src, &["sources", "hls"]).ok_or_else(|| ExtractError::unavailable("UR Play: no stream for this program"))?;
    let mut formats = vec![Format::hls("hls", &hls)];
    if jstr(&src, &["technicalFormat"]).as_deref() == Some("audio") {
        formats[0].vcodec = Some("none".into());
        formats[0].ext = "m4a".into();
    }
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        title: jstr(&ld, &["name"])
            .map(|t| crate::extract::util::html_unescape(&t))
            .or_else(|| slug.as_deref().map(title_from_slug))
            .unwrap_or_else(|| id.clone()),
        id,
        extractor: "URPlay".into(),
        webpage_url: page,
        description: jstr(&ld, &["description"]),
        duration: jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d)),
        thumbnail: jstr(&ld, &["thumbnailUrl"]).or_else(|| jstr(&ld, &["thumbnailUrl", "0"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let (id, slug) = parse_url("https://urplay.se/program/222967-en-foralders-dagbok-mitt-barn-skadar-sig-sjalv").unwrap();
        assert_eq!(id, "222967");
        assert_eq!(title_from_slug(&slug.unwrap()), "En foralders dagbok mitt barn skadar sig sjalv");
        assert_eq!(parse_url("https://urskola.se/Produkter/190031-Tripp-Trapp-Trad-Sovkudde").unwrap().0, "190031");
        assert!(!matches("https://urplay.se/serie/1"));
    }
}
