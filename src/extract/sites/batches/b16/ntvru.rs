//! NTV (`ntv.ru`): any page with a video names it in `ya:ovs:feed_url`; the player XML (`ntv.ru/vi<id>/`) lists the
//! MP4 files (low, high, WebM) and HLS/DASH playlists, and the Yandex video feed (`ntv.ru/exp/video/<id>`) the
//! metadata.

use crate::extract::util::{abs_url, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?ntv\.ru/(?:[^/#?]+/)*[^/?#&]+").unwrap()).is_match(url)
}

fn video_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"<meta property="ya:ovs:feed_url" content="https?://www\.ntv\.ru/(?:exp/)?video/(\d+)"#).unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

/// The text of the first element at `path` (local names) under `node`.
fn text_at(node: roxmltree::Node, path: &[&str]) -> Option<String> {
    let mut n = node;
    for p in path {
        n = n.children().find(|c| c.is_element() && c.tag_name().name() == *p)?;
    }
    let t: String = n.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect();
    let t = t.trim().to_string();
    (!t.is_empty()).then_some(t)
}

fn player_media(xml: &str, id: &str) -> Result<Media> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| ExtractError::parse(format!("NTV: unreadable player XML ({e})")))?;
    let data = doc.root_element().children().find(|c| c.has_tag_name("data")).ok_or_else(|| ExtractError::parse("NTV: no data in the player XML"))?;
    let video = data.children().find(|c| c.has_tag_name("video")).ok_or_else(|| ExtractError::unavailable("NTV: this video is not available"))?;
    let mut formats = Vec::new();
    for (fid, size) in [("file", "size"), ("hifile", "hisize"), ("webmfile", "webmsize")] {
        let Some(u) = text_at(video, &[fid]).map(|u| abs_url(&u)).filter(|u| u.starts_with("http")) else { continue };
        let ext = if fid == "webmfile" { "webm" } else { "mp4" };
        let mut f = Format::http(match fid { "file" => "lo", "hifile" => "hi", _ => "webm" }, &u, ext);
        f.filesize = text_at(video, &[size]).and_then(|s| s.parse().ok());
        // `file` is the low rendition, `hifile` the high one.
        f.preference = Some(match fid { "hifile" => 1, "file" => 0, _ => -1 });
        formats.push(f);
    }
    if let Some(h) = text_at(video, &["playback", "hls"]).map(|u| abs_url(&u)) {
        formats.push(Format::hls("hls", &h));
    }
    if let Some(d) = text_at(video, &["playback", "dash"]).map(|u| abs_url(&u)) {
        formats.push(Format::dash("dash", &d));
    }
    Ok(Media {
        id: id.to_string(),
        title: text_at(data, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "ntv.ru".into(),
        description: text_at(data, &["description"]),
        duration: text_at(video, &["totaltime"]).and_then(|s| s.parse().ok()),
        view_count: text_at(video, &["views"]).and_then(|s| s.parse().ok()),
        thumbnail: text_at(video, &["splash"]).map(|u| abs_url(&u)),
        formats,
        ..Default::default()
    })
}

/// Fills `m` from the Yandex video feed XML.
fn apply_feed(m: &mut Media, xml: &str) {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return };
    let root = doc.root_element();
    if let Some(t) = text_at(root, &["title"]) {
        m.title = t;
    }
    if let Some(d) = text_at(root, &["description"]) {
        m.description = Some(d);
    }
    if let Some(d) = text_at(root, &["duration"]).and_then(|s| s.parse().ok()) {
        m.duration = Some(d);
    }
    m.timestamp = text_at(root, &["create_date"]).and_then(|t| unix_from_iso(&t)).or(m.timestamp);
    m.upload_date = m.timestamp.map(crate::extract::util::date_from_unix);
    if let Some(tags) = text_at(root, &["tag"]) {
        m.tags = tags.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
    }
    if let Some(v) = text_at(root, &["stats", "views_total"]).and_then(|s| s.parse().ok()) {
        m.view_count = Some(v);
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (page, html) = http.get_text(url, &[]).await?;
    let id = video_id(&html).ok_or_else(|| ExtractError::unavailable("NTV: no video on this page"))?;
    let (_, xml) = http.get_text(&format!("https://www.ntv.ru/vi{id}/"), &[("Referer", &page)]).await?;
    let mut m = player_media(&xml, &id)?;
    if m.formats.is_empty() {
        return Err(ExtractError::unavailable("NTV: this video has no files"));
    }
    if let Ok((_, feed)) = http.get_text(&format!("https://www.ntv.ru/exp/video/{id}"), &[]).await {
        apply_feed(&mut m, &feed);
    }
    m.webpage_url = page;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(matches("https://www.ntv.ru/peredacha/svoya_igra/m58980/o818800"));
        assert!(matches("http://www.ntv.ru/novosti/863142/"));
        assert!(matches("https://www.ntv.ru/video/1797442"));
        assert!(!matches("https://www.ntv.ru/"));
        assert!(!matches("https://example.ru/novosti/1"));
        assert_eq!(video_id(r#"<meta property="ya:ovs:feed_url" content="https://www.ntv.ru/exp/video/746000" />"#).as_deref(), Some("746000"));
    }

    #[test]
    fn xml() {
        let player = r#"<?xml version="1.0" encoding="utf-8"?><player><data><title><![CDATA[Командующий]]></title>
            <video><totaltime>136</totaltime><size>14028800</size><file><![CDATA[https://ymedia-k.ntv.ru/a_lo.mp4?ts=1]]></file>
            <hisize>37888000</hisize><hifile><![CDATA[https://ymedia-k.ntv.ru/a.mp4?ts=1]]></hifile>
            <splash><![CDATA[//cdn2-static.ntv.ru/cob.jpg]]></splash><views>14258</views></video></data></player>"#;
        let mut m = player_media(player, "746000").unwrap();
        assert_eq!(m.title, "Командующий");
        assert_eq!(m.formats.len(), 2);
        assert_eq!(m.formats[1].filesize, Some(37888000));
        assert_eq!(m.thumbnail.as_deref(), Some("https://cdn2-static.ntv.ru/cob.jpg"));
        let feed = r#"<?xml version="1.0"?><ovs:video xmlns:ovs="http://webmaster.yandex.ru/schemas/video"><ovs:title><![CDATA[T2]]></ovs:title>
            <ovs:create_date>2014-03-19T13:40:13+04:00</ovs:create_date><ovs:tag>ВМС, захват</ovs:tag></ovs:video>"#;
        apply_feed(&mut m, feed);
        assert_eq!(m.title, "T2");
        assert_eq!(m.upload_date.as_deref(), Some("20140319"));
        assert_eq!(m.tags, vec!["ВМС", "захват"]);
    }
}
