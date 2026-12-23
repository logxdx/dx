//! Paramount Press Express (`paramountpressexpress.com/<section>/.../video/?watch=<id>`): the page's Brightcove video,
//! played with the bearer token the page carries (yt-dlp's ParamountPressExpress); a `yt-video/?watch=<id>` page is a
//! YouTube video. The site sends visitors outside the countries it serves to `/location-not-allowed`.

use super::common::{brightcove_token, cap};
use crate::extract::util::host;
use crate::extract::{ExtractError, Extracted, Http, Result};

/// (watch id, is it a YouTube page).
fn parts(url: &str) -> Option<(String, bool)> {
    if host(url) != "paramountpressexpress.com" {
        return None;
    }
    let c = crate::extract::util::regex_cached(r"^https?://(?:www\.)?paramountpressexpress\.com(?:/[\w-]+)+/(yt-)?video/?\?watch=([\w-]+)").ok()?.captures(url)?;
    Some((c[2].to_string(), c.get(1).is_some()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// An attribute of the `#vcbrightcoveplayer` element.
fn player_attr(html: &str, name: &str) -> Option<String> {
    let tag = cap(r#"(?s)(<[a-z-]+[^>]*\bid=["']vcbrightcoveplayer["'][^>]*>)"#, html, "")?;
    cap(&format!(r#"\b{name}\s*=\s*["']([^"']+)["']"#), &tag, "")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (id, youtube) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if youtube {
        return Ok(Extracted::Url { url: format!("https://www.youtube.com/watch?v={id}") });
    }
    let (final_url, html) = http.get_text(url, &[]).await?;
    if final_url.contains("/location-not-allowed") {
        return Err(ExtractError::new("GEO_BLOCKED", "Paramount Press Express isn't available in your country (try --proxy)"));
    }
    let video_id = cap(r#"\bvideo_id\s*=\s*["'](\d+)["']\s*,"#, &html, "").ok_or_else(|| ExtractError::parse("Paramount Press Express: no Brightcove id"))?;
    let token = cap(r#"\btoken\s*=\s*["']([\w.-]+)["']"#, &html, "").ok_or_else(|| ExtractError::parse("Paramount Press Express: no player token"))?;
    let account = player_attr(&html, "data-account").unwrap_or_else(|| "6055873637001".into());
    let player = player_attr(&html, "data-player").unwrap_or_else(|| "OtLKgXlO9F".into());
    let embed = player_attr(&html, "data-embed").unwrap_or_else(|| "default".into());
    let m = brightcove_token(http, &account, &player, &embed, &video_id, &token, url).await?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parts("https://www.paramountpressexpress.com/cbs-entertainment/shows/survivor/video/?watch=pnzew7e2hx"), Some(("pnzew7e2hx".into(), false)));
        assert_eq!(parts("https://www.paramountpressexpress.com/cbs-entertainment/video/?watch=2s5eh8kppc"), Some(("2s5eh8kppc".into(), false)));
        assert_eq!(parts("https://www.paramountpressexpress.com/paramount-plus/yt-video/?watch=OX9wJWOcqck"), Some(("OX9wJWOcqck".into(), true)));
        assert!(!matches("https://www.paramountpressexpress.com/cbs-entertainment/shows/survivor/"));
    }

    #[test]
    fn player() {
        let html = r#"<video-js id="vcbrightcoveplayer" data-account="123" data-player="abc" data-embed="default"></video-js>"#;
        assert_eq!(player_attr(html, "data-account").as_deref(), Some("123"));
        assert_eq!(player_attr(html, "data-player").as_deref(), Some("abc"));
        assert_eq!(player_attr("<div></div>", "data-player"), None);
    }
}
