//! DFB-TV (`tv.dfb.de/video/<slug>/<id>/`), the German football association's video site: the player's XML names
//! the video and its stream-access link, whose answer carries the Akamai-tokenised HLS manifest (the Flash-era HDS
//! one is left out). The site has since been folded into dfb.de, which the old links now redirect to.

use super::common::{get_status, re};
use crate::extract::util::{date_from_iso, html_unescape};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://tv\.dfb\.de/video/[^/?#]+/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The text of the first `<tag>` (CDATA unwrapped).
fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(r"(?s)<{tag}(?:\s[^>]*)?>(.*?)</{tag}>")).ok()?;
    let t = re.captures(xml)?[1].trim().to_string();
    let t = t.strip_prefix("<![CDATA[").and_then(|s| s.strip_suffix("]]>")).map(str::to_string).unwrap_or(t);
    Some(html_unescape(t.trim())).filter(|s| !s.is_empty())
}

/// The manifest link of a stream-access answer: `<token url="..." auth="..."/>`.
fn token_manifest(xml: &str) -> Option<String> {
    let tag = regex::Regex::new(r"<token\s[^>]*>").ok()?.find(xml)?;
    let a = super::common::attrs(tag.as_str());
    Some(format!("{}?hdnea={}", a.get("url")?, a.get("auth")?))
}

async fn xml(http: &Http, url: &str) -> Result<String> {
    let (status, final_url, body) = get_status(http, url, &[]).await?;
    if status >= 400 || !final_url.contains("tv.dfb.de") || !body.trim_start().starts_with('<') || body.contains("<html") {
        return Err(ExtractError::unavailable("DFB-TV: the video site is gone (tv.dfb.de now redirects to dfb.de)"));
    }
    Ok(body)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let info = xml(http, &format!("https://tv.dfb.de/server/hd_video.php?play={id}")).await?;
    let video = xml_text(&info, "video").ok_or_else(|| ExtractError::unavailable("DFB-TV: video not found"))?;
    let access = xml_text(&video, "url").ok_or_else(|| ExtractError::unavailable("DFB-TV: no stream for this video"))?;
    let access = if access.starts_with("//") { format!("https:{access}") } else { access };
    let mut formats = Vec::new();
    for u in [access.clone(), format!("{access}&area=&format=iphone")] {
        let Ok(answer) = xml(http, &u).await else { continue };
        if let Some(m) = token_manifest(&answer).filter(|m| !m.contains(".f4m")) {
            formats.push(Format::hls("hls", &m));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("DFB-TV: no HLS stream for this video"));
    }
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: xml_text(&video, "title").unwrap_or(id),
        extractor: "tv.dfb.de".into(),
        webpage_url: url.into(),
        upload_date: xml_text(&video, "time_date").and_then(|d| {
            // `14.07.2015` (or ISO).
            let p: Vec<&str> = d.split(['.', ' ']).collect();
            if p.len() >= 3 && p[2].len() == 4 { Some(format!("{}{}{}", p[2], p[1], p[0])) } else { date_from_iso(&d) }
        }),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_xml() {
        assert_eq!(video_id("http://tv.dfb.de/video/u-19-em-stimmen-zum-spiel-gegen-russland/11633/").as_deref(), Some("11633"));
        assert!(!matches("https://www.dfb.de/video/x/1"));
        let info = "<player><video><title><![CDATA[U 19-EM: Stimmen]]></title><url>//tv.dfb.de/server/sa.php?id=1</url><time_date>14.07.2015</time_date></video></player>";
        let v = xml_text(info, "video").unwrap();
        assert_eq!(xml_text(&v, "title").as_deref(), Some("U 19-EM: Stimmen"));
        assert_eq!(xml_text(&v, "url").as_deref(), Some("//tv.dfb.de/server/sa.php?id=1"));
        assert_eq!(token_manifest(r#"<data><token url="https://x/a.m3u8" auth="exp=1~hmac=2"/></data>"#).as_deref(), Some("https://x/a.m3u8?hdnea=exp=1~hmac=2"));
    }
}
