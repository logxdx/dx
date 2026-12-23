//! Filmweb.no trailers (`filmweb.no/trailere/article<id>.ece`, `filmweb.no/filmnytt/article<id>.ece`): the trailer
//! embed JSON names a TwentyThree player iframe, which is handed on. The `.ece` article pages and the embed endpoint
//! went away when filmweb.no was rebuilt; such links now answer "not found".

use super::common::search;
use crate::extract::util::{abs_url, html_unescape, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

/// (kind, article id).
fn article(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "filmweb.no" {
        return None;
    }
    let p = path_parts(url);
    let [kind, page] = p.as_slice() else { return None };
    if kind != "trailere" && kind != "filmnytt" {
        return None;
    }
    let id = page.strip_prefix("article")?.strip_suffix(".ece")?;
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| (kind.clone(), id.to_string()))
}

pub fn matches(url: &str) -> bool {
    article(url).is_some()
}

/// The iframe link in the embed code.
fn iframe(embed: &str) -> Option<String> {
    search(embed, &[r#"<iframe[^>]+src="([^"]+)"#]).map(|s| abs_url(&html_unescape(&s)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (kind, mut id) = article(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if kind == "filmnytt" {
        let (_, html) = http.get_text(url, &[]).await.map_err(gone)?;
        id = search(&html, &[r#"data-videoid="(\d+)""#]).ok_or_else(|| ExtractError::unavailable("Filmweb: no trailer in this article"))?;
    }
    let v = http
        .get_json(&format!("https://www.filmweb.no/template_v2/ajax/json_trailerEmbed.jsp?articleId={id}"), &[])
        .await
        .map_err(gone)?;
    let embed = v["embedCode"].as_str().unwrap_or_default();
    let url = iframe(embed).ok_or_else(|| ExtractError::parse("Filmweb: no player in the trailer embed"))?;
    Ok(Extracted::Url { url })
}

fn gone(e: ExtractError) -> ExtractError {
    if e.code == "NOT_FOUND" {
        ExtractError::unavailable("Filmweb: this trailer page no longer exists (filmweb.no retired its .ece article links)")
    } else {
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(article("http://www.filmweb.no/trailere/article1264921.ece"), Some(("trailere".into(), "1264921".into())));
        assert_eq!(article("http://www.filmweb.no/filmnytt/article1264921.ece").map(|a| a.0).as_deref(), Some("filmnytt"));
        assert!(!matches("https://www.filmweb.no/trailere"));
        assert!(!matches("https://www.filmweb.no/filmnytt/se-den-nye-traileren-til-vampyr"));
    }

    #[test]
    fn embed() {
        assert_eq!(
            iframe(r#"<iframe width="640" src="//filmweb.23video.com/v.ihtml/player.html?source=share&amp;photo%5fid=13033574"></iframe>"#).as_deref(),
            Some("https://filmweb.23video.com/v.ihtml/player.html?source=share&photo%5fid=13033574")
        );
    }
}
