//! Aeon videos (`aeon.co/videos/<slug>`): the page's JSON-LD names the Vimeo or YouTube embed, which dx's own
//! extractors play (Vimeo with aeon.co as the Referer it wants).

use crate::extract::util::{host, json_ld, jstr, path_parts, smuggle_referer};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;

pub fn matches(url: &str) -> bool {
    let p = path_parts(url);
    url.starts_with("http") && host(url) == "aeon.co" && p.len() >= 2 && p[0] == "videos" && !p[1].is_empty()
}

/// The `embedUrl` of the page's `VideoObject`.
fn embed(html: &str) -> Option<String> {
    let is_video = |v: &Value| v["@type"].as_str() == Some("VideoObject");
    json_ld(html).iter().find_map(|v| {
        let graph = v["@graph"].as_array().into_iter().flatten();
        std::iter::once(v).chain(graph).find(|o| is_video(o)).and_then(|o| jstr(o, &["embedUrl"]))
    })
    .filter(|u| u.starts_with("http") || u.starts_with("//"))
    .map(|u| if u.starts_with("//") { format!("https:{u}") } else { u })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let e = embed(&html).ok_or_else(|| ExtractError::unavailable("Aeon: no embedded video on this page"))?;
    let url = if host(&e) == "player.vimeo.com" { smuggle_referer(&e, "https://aeon.co/") } else { e };
    Ok(Extracted::Url { url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_embed() {
        assert!(matches("https://aeon.co/videos/raw-solar-storm-footage-is-the-punk-rock-antidote-to-sleek-james-webb-imagery"));
        assert!(!matches("https://aeon.co/essays/x"));
        assert!(!matches("https://aeon.co/videos"));
        let h = r#"<script type="application/ld+json">{"@type":"VideoObject","name":"x","embedUrl":"https://player.vimeo.com/video/1284717"}</script>"#;
        assert_eq!(embed(h).as_deref(), Some("https://player.vimeo.com/video/1284717"));
    }
}
