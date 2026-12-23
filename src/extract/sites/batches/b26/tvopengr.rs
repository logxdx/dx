//! OPEN TV (Greece) and ethnos.gr: a video (`tvopen.gr/watch/<id>/<slug>`) with its HLS, DASH and MP4 from the
//! site's player data endpoint and its details from the page's JSON-LD; an `ethnos.gr/watch/...` page and the embed
//! player (`[cdn.]tvopen.gr|ethnos.gr/embed/<id>`) lead to the canonical tvopen.gr page.

use super::common::{captures, media, og_title, search_html};
use crate::extract::util::{date_from_unix, html_unescape, json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

const WATCH: &str = r"^https?://((?:www\.)?(?:tvopen|ethnos)\.gr)/watch/(\d+)/([^/?#]+)";
const EMBED: &str = r"^(?:https?:)?//(?:www\.|cdn\.|)(?:tvopen|ethnos)\.gr/embed/(\d+)";

pub fn matches(url: &str) -> bool {
    captures(WATCH, url).is_some() || captures(EMBED, url).is_some()
}

/// The tvopen.gr page an ethnos.gr page or an embed names as canonical.
async fn canonical(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[]).await?;
    let next = meta(&html, &["og:url"])
        .filter(|u| captures(WATCH, u).is_some_and(|c| c[1].as_deref().is_some_and(|h| h.contains("tvopen.gr"))))
        .ok_or_else(|| ExtractError::unavailable("OPEN TV: this page names no video"))?;
    Ok(Extracted::Url { url: next })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let Some(c) = captures(WATCH, url) else {
        return if captures(EMBED, url).is_some() { canonical(http, url).await } else { Err(ExtractError::unsupported(url)) };
    };
    let (host, id) = (c[1].clone().unwrap_or_default(), c[2].clone().unwrap_or_default());
    if !host.contains("tvopen.gr") {
        return canonical(http, url).await;
    }
    let (_, html) = http.get_text(url, &[]).await?;
    let d = http.get_json(&format!("https://www.tvopen.gr/templates/data/player?cid={id}"), &[]).await?;
    let mut formats = Vec::new();
    for key in ["stream", "httpstream", "mpegdash"] {
        let Some(u) = jstr(&d, &[key]).filter(|u| u.starts_with("http")) else { continue };
        formats.push(if u.contains(".m3u8") {
            Format::hls(key, &u)
        } else if u.contains(".mpd") {
            Format::dash(key, &u)
        } else {
            Format::http(key, &u, "mp4")
        });
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("OPEN TV: this video has no stream"));
    }
    let ld = json_ld(&html).into_iter().find(|v| jstr(v, &["@type"]).as_deref() == Some("VideoObject")).unwrap_or_default();
    let title = jstr(&ld, &["name"]).map(|t| html_unescape(&t)).or_else(|| og_title(&html)).unwrap_or_else(|| id.clone());
    let mut m = media(&id, &title, "tvopengr:watch", url, formats);
    m.description = search_html(&html, &[r#"<span\b[^>]*\bclass="description"[^>]*>([^<]+)<"#])
        .or_else(|| jstr(&ld, &["description"]).map(|d| html_unescape(&d)))
        .or_else(|| meta(&html, &["og:description"]));
    m.duration = jstr(&ld, &["duration"]).and_then(|s| parse_duration(&s));
    m.timestamp = jstr(&ld, &["uploadDate"]).and_then(|s| unix_from_iso(&s));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.thumbnail = jstr(&ld, &["thumbnailUrl"]).or_else(|| jstr(&ld, &["thumbnailUrl", "0"])).or_else(|| meta(&html, &["og:image"]));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let c = captures(WATCH, "https://www.ethnos.gr/watch/101009/nikoskaprabelosdenexoymekanenanasthenhsemethmethmetallaxhomikron").unwrap();
        assert_eq!((c[1].as_deref(), c[2].as_deref()), (Some("www.ethnos.gr"), Some("101009")));
        assert!(matches("https://www.tvopen.gr/watch/100979/se28099agapaomenalla7cepeisodio267cmhthrargiapashskakias"));
        assert!(matches("https://cdn.ethnos.gr/embed/100963"));
        assert!(matches("https://tvopen.gr/embed/100963"));
        assert!(!matches("https://www.ethnos.gr/World/article/190604/x"));
    }
}
