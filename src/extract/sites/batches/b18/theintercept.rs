//! The Intercept's Field of Vision films (`theintercept.com/fieldofvision/<slug>`), as yt-dlp's TheIntercept
//! extractor: the page's `initialStoreTree` names the post's JW Player video, handed to dx's JW Player extractor.
//! Pages that embed a JW Player iframe instead are followed the same way.

use super::common::{rx, search};
use crate::extract::util::{host, jstr, json_after_re, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

fn slug(url: &str) -> Option<String> {
    if host(url) != "theintercept.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [f, s, ..] if f == "fieldofvision" && !s.is_empty() && s != "feed" && s != "page" => Some(s.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn media_id(html: &str, slug: &str) -> Option<String> {
    if let Some(tree) = json_after_re(html, &rx(r"initialStoreTree\s*=")) {
        for p in tree["resources"]["posts"].as_object().into_iter().flat_map(|o| o.values()) {
            if jstr(p, &["slug"]).as_deref() == Some(slug) {
                if let Some(v) = jstr(p, &["fov_videoid"]) {
                    return Some(v);
                }
            }
        }
    }
    search(r"(?:content\.jwplatform\.com|cdn\.jwplayer\.com)/(?:players|videos|previews|manifests)/([a-zA-Z0-9]{8})", html)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let s = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("The Intercept: this film is no longer online"),
        _ => e,
    })?;
    let id = media_id(&html, &s).ok_or_else(|| ExtractError::unavailable("The Intercept: no video on this page"))?;
    Ok(Extracted::Url { url: format!("https://cdn.jwplayer.com/v2/media/{id}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(slug("https://theintercept.com/fieldofvision/thisisacoup-episode-four-surrender-or-die/").as_deref(), Some("thisisacoup-episode-four-surrender-or-die"));
        assert_eq!(slug("https://theintercept.com/fieldofvision/"), None);
        assert_eq!(slug("https://theintercept.com/2017/03/08/x/"), None);
    }

    #[test]
    fn ids() {
        let h = r#"<script>window.initialStoreTree = {"resources":{"posts":{"1":{"slug":"a","fov_videoid":"AbCdEfGh","ID":46214}}}};</script>"#;
        assert_eq!(media_id(h, "a").as_deref(), Some("AbCdEfGh"));
        assert_eq!(media_id(r#"<iframe src="https://content.jwplatform.com/players/zJ39yHer-biiQQJhC.html">"#, "x").as_deref(), Some("zJ39yHer"));
    }
}
