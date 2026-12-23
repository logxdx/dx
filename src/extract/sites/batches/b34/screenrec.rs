//! ScreenRec shares (`screenrec.com/share/<id>`): the page names a clip of StreamingVideoProvider's player
//! (`webvideocore.net`), whose info XML gives the HLS link, title, description, date and poster.

use super::common::{js_object_after, media, search, unified_strdate};
use crate::extract::util::{enc, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

fn share_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?screenrec\.com/share/(\w{10})"])
}

pub fn matches(url: &str) -> bool {
    share_id(url).is_some()
}

/// The clip id the page's player is set up with: `vars.clip_id`, else `params.live_id`.
fn clip_id(page: &str) -> Option<String> {
    let s = |v: &serde_json::Value, k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    js_object_after(page, r"var\s+vars\s*=")
        .and_then(|v| s(&v, "clip_id"))
        .or_else(|| js_object_after(page, r"var\s+params\s*=").and_then(|v| s(&v, "live_id")))
}

/// The text of the first `<tag>` under `parent` (`info` or `info/meta`) of the XML.
fn xml_text(doc: &roxmltree::Document, parent: &[&str], tag: &str) -> Option<String> {
    let mut node = doc.root_element();
    for p in parent {
        node = node.children().find(|n| n.has_tag_name(*p))?;
    }
    node.children().find(|n| n.has_tag_name(tag)).and_then(|n| n.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = share_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let clip = clip_id(&page).ok_or_else(|| ExtractError::parse("ScreenRec: no clip id on the page"))?;
    let info_url = format!(
        "https://service.webvideocore.net/?l=info&a=xmlClipPath&page_url={}&clip_id={}&version=5&preview=0&timezone_offset=0&init=true",
        enc(url),
        enc(&clip)
    );
    let (_, xml) = http.get_text(&info_url, &[]).await?;
    let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).map_err(|e| ExtractError::parse(format!("ScreenRec: bad info XML ({e})")))?;
    let m3u8 = xml_text(&doc, &["info"], "url").ok_or_else(|| {
        let reason = xml_text(&doc, &["info"], "reason").filter(|r| r != "no reason");
        ExtractError::unavailable(format!("ScreenRec: no video link{}", reason.map(|r| format!(" ({r})")).unwrap_or_default()))
    })?;
    let title = xml_text(&doc, &["info", "meta"], "clip_title").or_else(|| xml_text(&doc, &["info"], "video_title")).unwrap_or_else(|| id.clone());
    let mut m = media("ScreenRec", &id, &title, url);
    m.formats = vec![Format::hls("hls", &m3u8)];
    m.thumbnail = xml_text(&doc, &["info", "meta"], "clip_image").or_else(|| xml_text(&doc, &["info"], "clip_image")).or_else(|| meta(&page, &["og:image"]));
    m.upload_date = xml_text(&doc, &["info", "meta"], "clip_date_created").and_then(|d| unified_strdate(&d));
    m.description = xml_text(&doc, &["info", "meta"], "clip_long_descr").or_else(|| xml_text(&doc, &["info", "meta"], "clip_descr"));
    m.duration = xml_text(&doc, &["info"], "duration").and_then(|d| d.parse().ok()).filter(|d: &f64| *d > 0.0);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_parsing() {
        assert_eq!(share_id("https://screenrec.com/share/lkmH0Zu5gM").as_deref(), Some("lkmH0Zu5gM"));
        assert!(share_id("https://screenrec.com/share/short").is_none());
        let page = r#"var vars = { player_id: "3BA8", playlist_id: "35", use_html5: true, };
            var params = { live_id: "2xqgcdjuf6kg", sel_playlist: "" };"#;
        assert_eq!(clip_id(page).as_deref(), Some("2xqgcdjuf6kg"));
        let page = r#"var vars = { clip_id: "abc123", use_html5: true }; var params = { live_id: "" };"#;
        assert_eq!(clip_id(page).as_deref(), Some("abc123"));
        let xml = "<links><info><url>https://s/a.m3u8</url><clip_image>i.jpg</clip_image><meta><clip_title>T</clip_title><clip_date_created>19 Nov 2026</clip_date_created></meta></info></links>";
        let doc = roxmltree::Document::parse(xml).unwrap();
        assert_eq!(xml_text(&doc, &["info"], "url").as_deref(), Some("https://s/a.m3u8"));
        assert_eq!(xml_text(&doc, &["info", "meta"], "clip_title").as_deref(), Some("T"));
        assert_eq!(xml_text(&doc, &["info", "meta"], "clip_image"), None);
    }
}
