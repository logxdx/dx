//! Cineverse's streaming sites (`www.` cineverse.com, asiancrush.com, dovechannel.com, screambox.com,
//! midnightpulp.com, fandor.com, retrocrush.tv): `/watch/<ID>` pages (Next.js `idetails`: HLS link, captions) and
//! `/details/<ID>` pages (a series' episodes, or the title's watch page). Error 1002 is a sign-in wall
//! (LOGIN_REQUIRED), 1200 a geo block. The sites' current player no longer puts `idetails` in the page and plays
//! Widevine streams (`drmScheme`): such a page answers DRM_PROTECTED.

use super::common::{next_data, re};
use crate::extract::util::{jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::sync::OnceLock;

const HOSTS: &str = r"cineverse\.com|asiancrush\.com|dovechannel\.com|screambox\.com|midnightpulp\.com|fandor\.com|retrocrush\.tv";

/// (host, kind "watch"/"details", id).
fn parts(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, &format!(r"^https?://www\.({HOSTS})/(watch|details)/([A-Z0-9]+)")).captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

fn age(code: &str) -> Option<u32> {
    let c = code.to_ascii_uppercase();
    Some(match c.trim_start_matches("TV-").trim_start_matches("TV") {
        "G" | "Y" | "Y7" | "NR" | "UNRATED" => 0,
        "PG" => 10,
        "PG-13" | "PG13" | "14" => 13,
        "R" | "MA" => 17,
        "NC-17" | "NC17" | "X" => 18,
        _ => return None,
    })
}

fn watch_media(idetails: &Value, id: &str, url: &str) -> Result<Media> {
    match idetails["err_code"].as_i64() {
        Some(1002) => return Err(ExtractError::login("Cineverse: sign in to watch this title (pass --cookies)")),
        Some(1200) => return Err(ExtractError::new("GEO_BLOCKED", "Cineverse: this title is not available from your location (try --proxy)")),
        _ => {}
    }
    let hls = jstr(idetails, &["url"]).ok_or_else(|| ExtractError::unavailable("Cineverse: no stream for this title"))?;
    let d = &idetails["details"];
    let mut m = Media {
        id: jstr(d, &["item_id"]).unwrap_or_else(|| id.to_string()),
        title: jstr(idetails, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "Cineverse".into(),
        webpage_url: url.to_string(),
        description: jstr(d, &["description"]),
        duration: jnum(idetails, &["duration"]).map(|n| n / 1000.0),
        age_limit: jstr(d, &["rating_code"]).and_then(|r| age(&r)),
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    };
    for k in ["cc_url_vtt", "subtitle_url"] {
        if let Some(u) = jstr(idetails, &[k]).filter(|u| u.starts_with("http")) {
            m.subtitles.entry("en".into()).or_default().push(Subtitle { ext: crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into()), url: u, name: None });
        }
    }
    Ok(m)
}

fn watch_link(host: &str, item: &Value) -> Option<String> {
    let id = jstr(item, &["item_id"])?;
    let title = jstr(item, &["title"]).unwrap_or_default();
    Some(format!("https://www.{host}/watch/{id}/{}", crate::extract::util::enc(&title)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (host, kind, id) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let props = next_data(&html).map(|n| n["props"]["pageProps"].clone()).ok_or_else(|| ExtractError::parse("Cineverse: no page data"))?;
    if kind == "watch" {
        let idetails = &props["idetails"];
        if !idetails.is_object() {
            if jstr(&props, &["drmScheme"]).is_some() {
                return Err(ExtractError::drm("Cineverse"));
            }
            return Err(ExtractError::unavailable("Cineverse: no video details on this page"));
        }
        return Ok(Extracted::Video(watch_media(idetails, &id, url)?));
    }
    let details = &props["itemDetailsData"];
    let mut entries: Vec<Entry> = Vec::new();
    for season in props["seasonEpisodes"].as_array().into_iter().flatten() {
        for ep in season["episodes"].as_array().into_iter().flatten() {
            if let Some(u) = watch_link(&host, ep) {
                entries.push(Entry { url: u, id: jstr(ep, &["item_id"]), title: jstr(ep, &["title"]), ..Default::default() });
            }
        }
    }
    if entries.is_empty() {
        if details["playback_err_msg"].as_str() == Some("This title is not available in your location.") {
            return Err(ExtractError::new("GEO_BLOCKED", "Cineverse: this title is not available in your location (try --proxy)"));
        }
        let u = watch_link(&host, details).ok_or_else(|| ExtractError::unavailable("Cineverse: no title on this page"))?;
        return Ok(Extracted::Url { url: u });
    }
    Ok(Extracted::Playlist(Playlist {
        id: id.clone(),
        title: jstr(details, &["title"]).unwrap_or(id),
        extractor: "CineverseDetails".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_answers() {
        assert_eq!(parts("https://www.asiancrush.com/watch/DMR00018919/Women-Who-Flirt"), Some(("asiancrush.com".into(), "watch".into(), "DMR00018919".into())));
        assert_eq!(parts("https://www.retrocrush.tv/details/1000000023012/Space-Adventure-COBRA-(Original-Japanese)").map(|p| p.1), Some("details".into()));
        assert!(!matches("https://asiancrush.com/watch/DMR00018919"));
        let i = json!({"url": "https://x/m.m3u8", "title": "Women Who Flirt", "duration": 5832000, "cc_url_vtt": "https://x/en.vtt", "details": {"item_id": "DMR00018919", "rating_code": "TV-14"}});
        let m = watch_media(&i, "DMR00018919", "u").unwrap();
        assert_eq!(m.duration, Some(5832.0));
        assert_eq!(m.age_limit, Some(13));
        assert!(m.subtitles.contains_key("en"));
        assert_eq!(watch_media(&json!({"err_code": 1002}), "x", "u").unwrap_err().code, "LOGIN_REQUIRED");
        assert_eq!(watch_link("asiancrush.com", &json!({"item_id": "NNVG4938", "title": "Hansel and Gretel"})).as_deref(), Some("https://www.asiancrush.com/watch/NNVG4938/Hansel+and+Gretel"));
    }
}
