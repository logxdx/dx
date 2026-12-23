//! BoxCast (`boxcast.tv/view-embed/<id>`, `boxcast.tv/channel/<ch>?b=<broadcast>`, `boxcast.tv/video-portal/<a>/<b>/<id>`):
//! the page's `BOXCAST_PRELOAD` (or the public broadcasts API) gives the broadcast and its view; a recorded broadcast
//! has an HLS playlist. A broadcast that is not recorded yet (upcoming or live-only) answers NOT_LIVE.

use super::common::{js_after, re};
use crate::extract::util::{date_from_unix, jstr, meta, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn display_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://boxcast\.tv/(?:view-embed/|channel/\w+\?(?:[^#]+&)?b=|video-portal/(?:\w+/){2})([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

fn media_from(b: &Value, view: &Value, html: &str, url: &str) -> Result<Media> {
    let id = jstr(b, &["id"]).ok_or_else(|| ExtractError::unavailable("BoxCast: no such broadcast"))?;
    let ts = jstr(b, &["streamed_at"]).or_else(|| jstr(b, &["starts_at"])).and_then(|t| unix_from_iso(&t));
    let mut m = Media {
        title: jstr(b, &["name"]).or_else(|| meta(html, &["og:title", "twitter:title"])).unwrap_or_else(|| id.clone()),
        id,
        extractor: "BoxCastVideo".into(),
        webpage_url: url.to_string(),
        description: jstr(b, &["description"]).or_else(|| meta(html, &["og:description", "twitter:description"])),
        thumbnail: jstr(b, &["preview"]).or_else(|| meta(html, &["og:image", "twitter:image"])),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        uploader: jstr(b, &["account_name"]),
        uploader_id: jstr(b, &["account_id"]),
        ..Default::default()
    };
    if jstr(view, &["status"]).as_deref() == Some("recorded") {
        if let Some(p) = jstr(view, &["playlist"]) {
            m.formats.push(Format::hls("hls", &p));
        }
    }
    Ok(m)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let pre = js_after(&html, r"var\s*BOXCAST_PRELOAD\s*=").unwrap_or(Value::Null);
    let mut b = pre["broadcast"]["data"].clone();
    if !b.is_object() {
        b = http.get_json(&format!("https://api.boxcast.com/broadcasts/{id}"), &[]).await?;
    }
    let mut view = pre["view"]["data"].clone();
    if !view.is_object() {
        let bid = jstr(&b, &["id"]).unwrap_or(id);
        view = http.get_json(&format!("https://api.boxcast.com/broadcasts/{bid}/view"), &[]).await.unwrap_or(Value::Null);
    }
    let m = media_from(&b, &view, &html, url)?;
    if m.formats.is_empty() {
        let status = jstr(&view, &["status"]).unwrap_or_else(|| "unknown".into());
        return Err(ExtractError::new("NOT_LIVE", format!("BoxCast: this broadcast has no recording to download (status: {status})")));
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_preload() {
        assert_eq!(
            display_id("https://boxcast.tv/view-embed/in-the-midst-of-darkness-light-prevails-an-interdisciplinary-symposium-ozmq5eclj50ujl4bmpwx").as_deref(),
            Some("in-the-midst-of-darkness-light-prevails-an-interdisciplinary-symposium-ozmq5eclj50ujl4bmpwx")
        );
        assert_eq!(display_id("https://boxcast.tv/video-portal/vctwevwntun3o0ikq7af/rvyblnn0fxbfjx5nwxhl/otbpltj2kzkveo2qz3ad").as_deref(), Some("otbpltj2kzkveo2qz3ad"));
        assert_eq!(display_id("https://boxcast.tv/channel/z03fqwaeaby5lnaawox2?b=ssihlw5gvfij2by8tkev").as_deref(), Some("ssihlw5gvfij2by8tkev"));
        assert!(!matches("https://boxcast.tv/channel/z03fqwaeaby5lnaawox2"));
        let html = r#"<script>var BOXCAST_PRELOAD = {
            broadcast: {"data":{"id":"da1eq","name":"Symposium","streamed_at":"2022-12-10T15:40:12Z","account_name":"CHD","account_id":"re8w"}},
            view: {"data":{"status":"recorded","playlist":"https://play.boxcast.com/p/x/v/all.m3u8"}}
        };</script>"#;
        let pre = js_after(html, r"var\s*BOXCAST_PRELOAD\s*=").unwrap();
        let m = media_from(&pre["broadcast"]["data"], &pre["view"]["data"], html, "u").unwrap();
        assert_eq!(m.id, "da1eq");
        assert_eq!(m.timestamp, Some(1670686812));
        assert_eq!(m.formats.len(), 1);
    }
}
