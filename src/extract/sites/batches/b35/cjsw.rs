//! CJSW 90.9 FM Calgary (`cjsw.com/program/<program>/episode/<date>`): a programme's episode, one MP3 named by the
//! page's play button (older episodes whose archive expired have none).

use super::common::{clean_html, re, search};
use crate::extract::util::{html_unescape, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn ids(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?cjsw\.com/program/([^/]+)/episode/(\d+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (program, episode) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let title = search(&page, &[r#"<h1[^>]+class=["']episode-header__title["'][^>]*>([^<]+)"#, r#"data-audio-title="([^"]+)""#, r"data-audio-title='([^']+)'"])
        .map(|t| html_unescape(t.trim()))
        .unwrap_or_else(|| format!("{program} {episode}"));
    let audio = search(&page, &[r#"<button[^>]+data-audio-src="([^"]+)""#, r"<button[^>]+data-audio-src='([^']+)'"])
        .map(|u| html_unescape(&u))
        .ok_or_else(|| ExtractError::unavailable("CJSW: this episode's audio is no longer online"))?;
    let id = search(&audio, &[r"/([\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12})\.mp3"]).unwrap_or_else(|| format!("{program}/{episode}"));
    let ext = url_ext(&audio).unwrap_or_else(|| "mp3".into());
    let series = search(&page, &[r#"data-showname="([^"]+)""#, r"data-showname='([^']+)'"]).map(|s| html_unescape(&s)).unwrap_or(program);
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "CJSW".into(),
        webpage_url: url.into(),
        description: search(&page, &[r"(?s)<p>(.+?)</p>"]).map(|d| clean_html(&d)).filter(|d| !d.is_empty()),
        channel: Some(series),
        formats: vec![Format::http(&ext, &audio, &ext).audio_only(if ext == "mp3" { "mp3" } else { "aac" })],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn links() {
        assert_eq!(super::ids("http://cjsw.com/program/road-pops/episode/20170707/"), Some(("road-pops".into(), "20170707".into())));
        assert!(!super::matches("https://cjsw.com/program/road-pops/"));
    }
}
