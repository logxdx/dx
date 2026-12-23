//! VTV (Vietnam): VTVGo (`vtvgo.vn/kho-video/<slug>-<id>.html`, `/tin-tuc/...`, `/digital/detail.php?content_id=<id>`):
//! the page's player HLS link; and vtv.vn videos (`vtv.vn/video/<slug>-<id>.htm`): the highlighted player's
//! `data-vid`, served as `cdn-videos.vtv.vn/<path>/master.m3u8`.

use super::common::cap;
use crate::extract::util::{html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

enum Kind {
    VtvGo(String),
    Vtv(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(id) = cap(r"^https?://(?:www\.)?vtvgo\.vn/(?:kho-video|tin-tuc)/[\w.-]*?(\d+)(?:\.[a-z]+|/)?(?:$|[?#])", url, "") {
        return Some(Kind::VtvGo(id));
    }
    if let Some(id) = cap(r"^https?://(?:www\.)?vtvgo\.vn/digital/detail\.php\?(?:[^#]+&)?content_id=(\d+)", url, "") {
        return Some(Kind::VtvGo(id));
    }
    cap(r"^https?://(?:www\.)?vtv\.vn/video/[\w-]*?(\d+)\.htm", url, "").map(Kind::Vtv)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The vtv.vn player's `data-vid` (`vtv.mediacdn.vn/<path>.mp4`) inside the highlighted video box.
fn vtv_master(html: &str) -> Option<String> {
    // Older pages: the player inside `video-highlight-box`; today's: the first `VCSortableInPreviewMode` player whose
    // `data-vid` is a media path (the related-video list's `data-vid`s are bare numbers).
    let start = html.find("video-highlight-box").unwrap_or(0);
    let rest = &html[start..];
    let re = crate::extract::util::regex_cached(r#"(?s)<div[^>]+class="VCSortableInPreviewMode"[^>]*?data-vid=["']([^"']*/[^"']+)["']"#).ok()?;
    let vid = re.captures(rest)?[1].to_string();
    let vid = html_unescape(&vid);
    let path = vid.strip_prefix("vtv.mediacdn.vn/").unwrap_or(&vid);
    Some(format!("https://cdn-videos.vtv.vn/{path}/master.m3u8"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    let (id, m3u8, extractor) = match k {
        Kind::VtvGo(id) => {
            let m = cap(r#"(?:var\s+link\s*=\s*|addPlayer\()["'](https://[^"']+/index\.m3u8)["']"#, &html, "");
            let m = match m {
                Some(m) => m,
                // VTVGo moved to a new web app (`/watch/<id>`) that loads its player from an API with a platform
                // handshake dx doesn't implement; old article pages still carry the link.
                None if final_url.contains("/watch/") => {
                    return Err(ExtractError::new(
                        "EXTRACTOR_FAILED",
                        "VTVGo: this page is the new VTVGo web app, whose player API dx doesn't support yet",
                    ))
                }
                None => return Err(ExtractError::unavailable("VTVGo: no video on this page")),
            };
            (id, m, "VTVGo")
        }
        Kind::Vtv(id) => {
            let m = vtv_master(&html).ok_or_else(|| ExtractError::unavailable("VTV: no video on this page"))?;
            (id, m, "VTV")
        }
    };
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: meta(&html, &["og:title"]).unwrap_or_else(|| id.clone()),
        extractor: extractor.into(),
        webpage_url: url.to_string(),
        description: meta(&html, &["og:description"]),
        thumbnail: meta(&html, &["og:image"]),
        formats: vec![Format::hls("hls", &m3u8)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let id = |u| match kind(u) {
            Some(Kind::VtvGo(i)) => format!("go:{i}"),
            Some(Kind::Vtv(i)) => format!("vtv:{i}"),
            None => String::new(),
        };
        assert_eq!(id("https://vtvgo.vn/kho-video/bep-vtv-vit-chao-rieng-so-24-888456.html"), "go:888456");
        assert_eq!(id("https://vtvgo.vn/tin-tuc/hot-search-1-zlife-khong-ngo-toi-phai-khong-862074"), "go:862074");
        assert_eq!(id("https://vtvgo.vn/kho-video/918311.html"), "go:918311");
        assert_eq!(id("https://vtvgo.vn/kho-video/888456"), "go:888456");
        assert_eq!(id("https://vtvgo.vn/digital/detail.php?digital_id=168&content_id=918634"), "go:918634");
        assert_eq!(id("https://vtvgo.vn/digital/detail.php?content_id=919358"), "go:919358");
        assert_eq!(id("https://vtv.vn/video/thoi-su-20h-vtv1-12-6-2024-680411.htm"), "vtv:680411");
        assert_eq!(id("https://vtv.vn/the-gioi.htm"), "");
    }

    #[test]
    fn vtv_player() {
        let html = r#"<div class="video-highlight-box"><div class="VCSortableInPreviewMode" data-vid="vtv.mediacdn.vn/66349b/2024/06/12/a.mp4" data-x="1"></div></div>"#;
        assert_eq!(vtv_master(html).as_deref(), Some("https://cdn-videos.vtv.vn/66349b/2024/06/12/a.mp4/master.m3u8"));
        let now = r#"<div data-vid="108699057"></div><div class="VCSortableInPreviewMode" data-expand="true" type="VideoStream"
            data-videoFocus-id="680411"
            data-vid="vtv.mediacdn.vn/66/2024/06/12/h264/mp4/b.mp4" data-info="x">"#;
        assert_eq!(vtv_master(now).as_deref(), Some("https://cdn-videos.vtv.vn/66/2024/06/12/h264/mp4/b.mp4/master.m3u8"));
    }
}
