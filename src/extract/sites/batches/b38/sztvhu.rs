//! Szombathelyi TV (yt-dlp's SztvHu, `sztv.hu/<section>/<slug>-<id>`, `www.tvszombathely.hu/...`): the page (in
//! ISO-8859-2) configures its player with `file: "mp4:<file>"`, served from `media.sztv.hu/vod/<file>`. The site's
//! redesign commented its player out and the media host no longer answers, so pages now give VIDEO_UNAVAILABLE.

use super::common::{get_raw, latin2, re, status_error};
use crate::extract::util::{html_unescape, meta};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

const SITE: &str = "SZTV";

fn video_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r"^https?://(?:(?:www\.)?sztv\.hu|www\.tvszombathely\.hu)/[^/]+/.+-([0-9]+)").captures(url)?[1].to_string())
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn parse(id: &str, url: &str, html: &str) -> Option<Media> {
    static FILE: OnceLock<regex::Regex> = OnceLock::new();
    static TITLE: OnceLock<regex::Regex> = OnceLock::new();
    static PLAIN: OnceLock<regex::Regex> = OnceLock::new();
    let file = re(&FILE, r#"file: "...:(.*?)","#).captures(html)?[1].to_string();
    let title = re(&TITLE, r#"<meta name="title" content="([^"]*?) - [^-]*? - [^-]*?""#)
        .captures(html)
        .or_else(|| re(&PLAIN, r#"<meta name="title" content="([^"]*)""#).captures(html))
        .map(|c| html_unescape(c[1].trim()))
        .unwrap_or_else(|| id.to_string());
    Some(Media {
        id: id.to_string(),
        title,
        extractor: "SztvHu".into(),
        webpage_url: url.to_string(),
        description: meta(html, &["description"]),
        thumbnail: meta(html, &["og:image"]),
        formats: vec![Format::http("mp4", &format!("http://media.sztv.hu/vod/{file}"), "mp4")],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (status, final_url, bytes) = get_raw(http, url, &[]).await?;
    if !(200..300).contains(&status) {
        return Err(status_error(SITE, "the page", status));
    }
    let html = match std::str::from_utf8(&bytes) {
        Ok(s) => s.to_string(),
        Err(_) => latin2(&bytes),
    };
    parse(&id, &final_url, &html).map(Extracted::Video).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: this page no longer has a playable video")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(
            video_id("http://sztv.hu/hirek/cserkeszek-nepszerusitettek-a-kornyezettudatos-eletmodot-a-savaria-teren-20130909").as_deref(),
            Some("20130909")
        );
        assert!(matches("http://www.tvszombathely.hu/hirek/x-y-123"));
        assert!(!matches("https://www.sztv.hu/"));
        let html = latin2(b"<meta name=\"title\" content=\"Cserk\xe9szek a Savaria t\xe9ren - H\xedrek - SZTV\"><meta name=\"description\" content=\"A z\xf6ld nap\"/><script>jwplayer('p').setup({file: \"mp4:130909zoldnap.mp4\",});</script>");
        let m = parse("20130909", "u", &html).unwrap();
        assert_eq!(m.title, "Cserkészek a Savaria téren");
        assert_eq!(m.formats[0].url, "http://media.sztv.hu/vod/130909zoldnap.mp4");
        assert_eq!(m.description.as_deref(), Some("A zöld nap"));
        assert!(parse("1", "u", "/* var src = \"mp4:x.mp4\"; */").is_none());
    }
}
