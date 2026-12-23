//! Televize Noe (`tvnoe.cz/porad/<id>-<slug>`): a programme's stream. yt-dlp reads the old `var INIT_PLAYER = {...}`
//! tracks; today's pages start a Shaka player with `var _url = "...mpd"`. dx reads either.

use super::common::{cap, js_after};
use crate::extract::util::{html_unescape, meta, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn video_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.)?tvnoe\.cz/porad/([\w-]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn text(html_frag: &str) -> String {
    let t = crate::extract::util::regex_cached(r"<[^>]+>").map(|r| r.replace_all(html_frag, " ").into_owned()).unwrap_or_default();
    html_unescape(&t.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn formats(html: &str) -> Vec<Format> {
    let mut out = Vec::new();
    if let Some(p) = js_after(html, r"var\s+INIT_PLAYER\s*=") {
        for t in p["tracks"].as_array().into_iter().flatten() {
            let Some(src) = t["src"].as_str().filter(|s| s.starts_with("http")) else { continue };
            let ty = t["type"].as_str().unwrap_or("").to_ascii_lowercase();
            if ty.contains("mpegurl") || src.contains(".m3u8") {
                out.push(Format::hls("hls", src));
            } else if ty.contains("dash") || src.contains(".mpd") {
                out.push(Format::dash("dash", src));
            }
        }
    }
    if out.is_empty() {
        if let Some(u) = cap(r#"var\s+_url\s*=\s*"([^"]+)""#, html, "") {
            let u = u.replace("\\/", "/");
            if u.contains(".m3u8") {
                out.push(Format::hls("hls", &u));
            } else {
                out.push(Format::dash("dash", &u));
            }
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    let formats = formats(&html);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("TV Noe: no video on this page"));
    }
    let h1 = cap(r"(?s)<h1[^>]*>(.*?)</h1>", &html, "").map(|t| text(&t)).filter(|t| !t.is_empty());
    let h2 = cap(r"(?s)<h2[^>]*>(.*?)</h2>", &html, "").map(|t| text(&t)).filter(|t| !t.is_empty());
    let release = crate::extract::util::regex_cached(r"Premiéra:\s*(?:<[^>]+>\s*)*(\d{1,2})\.(\d{1,2})\.(\d{4})")
        .ok()
        .and_then(|r| r.captures(&html))
        .and_then(|c| Some(format!("{}{:02}{:02}", &c[3], c[2].parse::<u32>().ok()?, c[1].parse::<u32>().ok()?)));
    let poster = cap(r#"(?s)<[^>]+id=["']player-live["'][^>]*\bposter=["']([^"']+)"#, &html, "").map(|p| url_join("https://www.tvnoe.cz/", &p));
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: h2.clone().or_else(|| meta(&html, &["og:title"])).unwrap_or(id),
        extractor: "tvnoe".into(),
        webpage_url: final_url,
        description: cap(r#"(?s)<p\s+class="">(.+?)</p>"#, &html, "").map(|d| text(&d)).filter(|d| !d.is_empty()).or_else(|| meta(&html, &["og:description", "description"])),
        channel: h1.filter(|h| Some(h) != h2.as_ref()),
        upload_date: release,
        thumbnail: poster.or_else(|| meta(&html, &["og:image"])),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://www.tvnoe.cz/porad/43216-outdoor-films-s-mudr-tomasem-kempnym-pomahat-potrebnym-nejen-u-nas").as_deref(), Some("43216-outdoor-films-s-mudr-tomasem-kempnym-pomahat-potrebnym-nejen-u-nas"));
        assert!(!matches("https://www.tvnoe.cz/porady"));
    }

    #[test]
    fn players() {
        let old = r#"<script>var INIT_PLAYER = {tracks: [{src: "https://x/a.m3u8", type: "application/x-mpegURL"}, {src: "https://x/a.mpd", type: "application/dash+xml"}]};</script>"#;
        assert_eq!(formats(old).len(), 2);
        let new = r#"<script>var _url     = "https:\/\/noe-vod.cdn.cra.cz\/x\/a.ism\/.mpd";</script>"#;
        let f = formats(new);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].url, "https://noe-vod.cdn.cra.cz/x/a.ism/.mpd");
        assert_eq!(f[0].protocol, crate::extract::Protocol::Dash);
    }
}
