//! Daystar clips (yt-dlp's DaystarClip, `daystar:clip`): `player.daystar.tv/<id>`. The page embeds a Lightcast
//! player (`lightcast.com/embed/player.php?...`); the player's config (`config2.php`, which the player page now names
//! with a signed `ct` query) lists the HLS sources, given with the player as Referer.

use super::common::{js_to_json, meta_any, rx, search};
use crate::extract::util::{html_unescape, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn clip_id(url: &str) -> Option<String> {
    rx(r"^https?://player\.daystar\.tv/(\w+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    clip_id(url).is_some()
}

/// The config URL: the one the player page names (`var configUrl = '...'`), else yt-dlp's `player.php` ->
/// `config2.php` swap.
fn config_url(iframe: &str, player_page: Option<&str>) -> String {
    player_page
        .and_then(|p| search(p, &[r#"configUrl\s*=\s*['"]([^'"]+)['"]"#]))
        .map(|u| url_join(iframe, &html_unescape(&u)))
        .unwrap_or_else(|| iframe.replace("player.php", "config2.php"))
}

/// The m3u8 links of the config's `sources: [...]` and its poster.
fn parse_config(cfg: &str) -> (Vec<String>, Option<String>) {
    let sources: Value = search(cfg, &[r"(?s)sources:\s*(\[.*?\])"])
        .and_then(|s| serde_json::from_str(&js_to_json(&s)).ok())
        .unwrap_or(Value::Null);
    let links = sources
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["type"].as_str() == Some("m3u8"))
        .filter_map(|s| s["file"].as_str())
        .map(|f| url_join("https://www.lightcast.com/embed/", f))
        .collect();
    let image = search(cfg, &[r#"image:\s*"([^"]+)"#]).map(|s| s.replace("\\/", "/"));
    (links, image)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = clip_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let iframe = search(&html, &[r#"<iframe[^>]+src="([^"]+)""#])
        .map(|s| html_unescape(&s))
        .ok_or_else(|| ExtractError::parse("Daystar: no player on the page"))?;
    let player = http.get_text(&iframe, &[("Referer", url)]).await.ok().map(|(_, b)| b);
    let cfg_url = config_url(&iframe, player.as_deref());
    let (_, cfg) = http.get_text(&cfg_url, &[("Referer", &iframe)]).await?;
    let (links, image) = parse_config(&cfg);
    if links.is_empty() {
        return Err(ExtractError::unavailable("Daystar: the player lists no HLS source"));
    }
    let formats = links.iter().enumerate().map(|(i, u)| {
        Format::hls(if i == 0 { "hls" } else { "hls-2" }, u).header("Referer", &iframe)
    });
    Ok(Extracted::Video(Media {
        title: meta_any(&html, &["og:title", "twitter:title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "daystar:clip".into(),
        webpage_url: url.into(),
        description: meta_any(&html, &["og:description", "twitter:description"]),
        thumbnail: image.or_else(|| meta_any(&html, &["og:image"])),
        formats: formats.collect(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_config() {
        assert_eq!(clip_id("https://player.daystar.tv/0MTO2ITM").as_deref(), Some("0MTO2ITM"));
        assert!(!matches("https://www.daystar.tv/watch"));
        let iframe = "https://www.lightcast.com/embed/player.php?autoStart=0&id=439621";
        assert_eq!(config_url(iframe, None), "https://www.lightcast.com/embed/config2.php?autoStart=0&id=439621");
        let p = "var configUrl = 'config2.php?autoStart=0&id=439621&ct=abc&refererURL=x';";
        assert_eq!(config_url(iframe, Some(p)), "https://www.lightcast.com/embed/config2.php?autoStart=0&id=439621&ct=abc&refererURL=x");
        let cfg = r#"jwplayer("p").setup({ image: "https:\/\/st1.cdn01.net\/t.jpg", sources: [{file: "playlist_m3u8_vod2.php?code=eyJ&play_id=1",type: "m3u8",},{file: "x.mp4", type: "mp4"}], });"#;
        let (l, img) = parse_config(cfg);
        assert_eq!(l, vec!["https://www.lightcast.com/embed/playlist_m3u8_vod2.php?code=eyJ&play_id=1"]);
        assert_eq!(img.as_deref(), Some("https://st1.cdn01.net/t.jpg"));
    }
}
