//! Embedly cards (`cdn.embedly.com/widgets/media.html?src=<embed>&url=<page>`): the embedded link, handed to the
//! dx extractor that takes it (a YouTube playlist or channel page by its `url`, anything else by its `src`).

use crate::extract::util::{host, query_param, smuggle_referer};
use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    matches!(u.scheme(), "http" | "https")
        && matches!(u.host_str(), Some("embedly.com" | "www.embedly.com" | "cdn.embedly.com"))
        && u.path() == "/widgets/media.html"
        && u.query_pairs().any(|(k, v)| (k == "src" || k == "url") && !v.is_empty())
}

/// A YouTube link that names a playlist or a channel (yt-dlp's YouTube tab pages).
fn youtube_tab(url: &str) -> bool {
    let h = host(url);
    if !(h == "youtube.com" || h.ends_with(".youtube.com") || h == "youtube-nocookie.com") {
        return false;
    }
    let path = url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default();
    query_param(url, "list").is_some()
        || ["/playlist", "/channel/", "/c/", "/user/", "/@"].iter().any(|p| path.starts_with(p))
}

/// The link the card embeds.
fn target(url: &str) -> Option<String> {
    let page = query_param(url, "url").filter(|u| u.starts_with("http"));
    if let Some(p) = page.as_ref().filter(|p| youtube_tab(p)) {
        return Some(p.clone());
    }
    let src = query_param(url, "src").filter(|u| !u.is_empty()).or(page)?;
    let src = if src.starts_with("//") { format!("https:{src}") } else { src };
    // Players that only play on the embedding page get the card as their Referer (yt-dlp smuggles it to all).
    Some(match host(&src).as_str() {
        "player.vimeo.com" | "players.brightcove.net" | "fast.wistia.net" => smuggle_referer(&src, url),
        _ => src,
    })
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    let url = target(url).ok_or_else(|| ExtractError::unsupported(url))?;
    Ok(Extracted::Url { url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        let yt = "https://cdn.embedly.com/widgets/media.html?src=http%3A%2F%2Fwww.youtube.com%2Fembed%2Fvideoseries%3Flist%3DUUGLim4T2loE5rwCMdpCIPVg&url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DSU4fj_aEMVw%26list%3DUUGLim4T2loE5rwCMdpCIPVg&image=http%3A%2F%2Fi.ytimg.com%2Fvi%2FSU4fj_aEMVw%2Fhqdefault.jpg&key=8ee8a2e6a8cc47aab1a5ee67f9a178e0&type=text%2Fhtml&schema=youtube&autoplay=1";
        assert!(matches(yt));
        assert_eq!(target(yt).as_deref(), Some("https://www.youtube.com/watch?v=SU4fj_aEMVw&list=UUGLim4T2loE5rwCMdpCIPVg"));
        let vimeo = "https://cdn.embedly.com/widgets/media.html?src=https://player.vimeo.com/video/1234567?h=abcdefgh";
        assert!(matches(vimeo));
        assert!(target(vimeo).unwrap().starts_with("https://player.vimeo.com/video/1234567?h=abcdefgh#dx-referer="));
        let plain = "https://cdn.embedly.com/widgets/media.html?src=https%3A%2F%2Fwww.youtube.com%2Fembed%2FpfUK_ADTvgY&url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DpfUK_ADTvgY";
        assert_eq!(target(plain).as_deref(), Some("https://www.youtube.com/embed/pfUK_ADTvgY"));
        assert!(!matches("https://cdn.embedly.com/widgets/media.html?type=text"));
        assert!(!matches("https://embed.ly/widgets/media.html?src=x"));
    }
}
