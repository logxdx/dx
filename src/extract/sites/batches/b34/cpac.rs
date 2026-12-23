//! CPAC (cpac.ca): an episode (`cpac.ca/episode?id=<uuid>`, `/l-episode?id=` in French, and the site's current
//! `cpac.ca/<program>/episode/<slug>?id=<uuid>` links) through the site's episode-info service, with its HLS and the
//! title/description in the link's language; a program's latest episodes (`/program?id=<n>`, `/emission?id=<n>`)
//! through the program item-list service; and a search (`/search?key=...`, `/search?programId=<n>`,
//! `/rechercher?...`) from the server-rendered result pages.

use super::common::{media, rx, search};
use crate::extract::util::{date_from_unix, html_unescape, jstr, parse_duration, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Playlist, Result};
use serde_json::Value;

const BASE: &str = "https://www.cpac.ca";

fn episode(url: &str) -> Option<(String, bool)> {
    let c = rx(r"^https?://(?:www\.)?cpac\.ca/(?:[^/?#]+/)?(l-)?episode(?:/[^/?#]+)?\?(?:[^#]*&)?id=([\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12})").captures(url)?;
    Some((c[2].to_string(), c.get(1).is_some()))
}

/// (query part like `id=6`, French?, program list?) of a program or search link.
fn listing(url: &str) -> Option<(String, bool, bool)> {
    let c = rx(r"(?i)^https?://(?:www\.)?cpac\.ca/(program|search|emission|rechercher)\?(?:[^&]+&)*?(id=\d+|programId=\d+|key=[^&#]+)").captures(url)?;
    let kind = c[1].to_ascii_lowercase();
    Some((c[2].to_string(), matches!(kind.as_str(), "emission" | "rechercher"), matches!(kind.as_str(), "program" | "emission")))
}

pub fn matches(url: &str) -> bool {
    episode(url).is_some() || listing(url).is_some()
}

fn lang_field(d: &Value, name: &str, fr: bool) -> Option<String> {
    jstr(d, &[&format!("{name}_{}_t", if fr { "fr" } else { "en" })]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn episode_entry(d: &Value, fr: bool) -> Option<Entry> {
    let id = jstr(d, &["episodeId"])?;
    let path = jstr(d, &[if fr { "url_fr_s" } else { "url_en_s" }]).unwrap_or_else(|| format!("/{}episode?id={id}", if fr { "l-" } else { "" }));
    Some(Entry {
        url: url_join(BASE, &path),
        id: Some(id),
        title: lang_field(d, "title", fr),
        duration: jstr(d, &["videoDuration"]).and_then(|t| parse_duration(&t)),
        uploader: None,
    })
}

async fn extract_episode(http: &Http, url: &str, id: &str, fr: bool) -> Result<Extracted> {
    let fr = fr || url.contains("/l-episode");
    let info = http.get_json(&format!("{BASE}/api/1/services/episode-info.json?crafterSite=cpacca&id={id}"), &[]).await?;
    let d = &info["component"]["details"];
    if !d.is_object() {
        return Err(ExtractError::unavailable("CPAC: no such episode"));
    }
    let video = jstr(d, &["videoUrl"]).ok_or_else(|| ExtractError::unavailable("CPAC: this episode has no video (yet)"))?;
    let title = lang_field(d, "title", fr).or_else(|| lang_field(d, "title", !fr)).unwrap_or_else(|| id.to_string());
    let mut m = media("cpac", id, &title, url);
    let mut f = Format::hls("hls", &video);
    f.language = Some(if fr { "fr" } else { "en" }.into());
    m.formats = vec![f];
    m.description = lang_field(d, "description", fr);
    m.timestamp = jstr(d, &["liveDateTime"]).and_then(|t| unix_from_iso(&t));
    m.upload_date = m.timestamp.map(date_from_unix);
    m.duration = jstr(d, &["videoDuration"]).and_then(|t| parse_duration(&t)).filter(|d| *d > 0.0);
    m.thumbnail = jstr(d, &[if fr { "image_fr_s" } else { "image_en_s" }]);
    m.channel = lang_field(d, "category", fr);
    m.is_live = jstr(d, &["type"]).map(|t| t == "live");
    if let Some(c) = lang_field(d, "category", fr) {
        m.tags = vec![c];
    }
    Ok(Extracted::Video(m))
}

/// Episode ids and links of a server-rendered search page.
fn search_links(page: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for c in rx(r#"href="([^"]*episode[^"]*\?id=([\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}))""#).captures_iter(page) {
        if !out.iter().any(|(id, _)| id == &c[2]) {
            out.push((c[2].to_string(), html_unescape(&c[1])));
        }
    }
    out
}

async fn extract_listing(http: &Http, url: &str, query: &str, fr: bool, program: bool) -> Result<Extracted> {
    let mut entries = Vec::new();
    let mut title = query.split('=').nth(1).unwrap_or(query).to_string();
    if program {
        let pid = query.trim_start_matches("id=");
        let list = http.get_json(&format!("{BASE}/api/1/services/item-list-program.json?crafterSite=cpacca&id={pid}"), &[]).await?;
        entries = list["item"].as_array().into_iter().flatten().filter_map(|d| episode_entry(d, fr)).collect();
        if let Some(t) = list["item"].get(0).and_then(|d| lang_field(d, "category", fr)) {
            title = t;
        }
    } else {
        let sep = if url.contains('?') { '&' } else { '?' };
        for page_no in 1..=50 {
            let u = if page_no == 1 { url.to_string() } else { format!("{}{sep}page={page_no}", url.split('#').next().unwrap_or(url)) };
            let (_, page) = http.get_text(&u, &[]).await?;
            let before = entries.len();
            for (id, link) in search_links(&page) {
                if !entries.iter().any(|e: &Entry| e.id.as_deref() == Some(&id)) {
                    entries.push(Entry { url: url_join(BASE, &link), id: Some(id), ..Default::default() });
                }
            }
            let has_next = rx(r#"<button id="pagination__control_next"[^>]*>"#).find(&page).is_some_and(|b| !b.as_str().contains("disabled"));
            if entries.len() == before || !has_next {
                break;
            }
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: query.to_string(),
        title,
        extractor: "cpac:playlist".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((id, fr)) = episode(url) {
        return extract_episode(http, url, &id, fr).await;
    }
    let (query, fr, program) = listing(url).ok_or_else(|| ExtractError::unsupported(url))?;
    extract_listing(http, url, &query, fr, program).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        let id = "fc7edcae-4660-47e1-ba61-5b7f29a9db0f";
        assert_eq!(episode(&format!("https://www.cpac.ca/episode?id={id}")), Some((id.into(), false)));
        assert_eq!(episode(&format!("https://www.cpac.ca/l-episode?id={id}")), Some((id.into(), true)));
        assert_eq!(episode(&format!("https://www.cpac.ca/headline-politics/episode/news-conference?id={id}")), Some((id.into(), false)));
        assert_eq!(episode(&format!("https://www.cpac.ca/a-la-une/l-episode/point-de-presse?id={id}")), Some((id.into(), true)));
        assert_eq!(listing("https://www.cpac.ca/program?id=6"), Some(("id=6".into(), false, true)));
        assert_eq!(listing("https://www.cpac.ca/emission?id=6"), Some(("id=6".into(), true, true)));
        assert_eq!(listing("https://www.cpac.ca/search?key=hudson&type=all&order=desc"), Some(("key=hudson".into(), false, false)));
        assert_eq!(listing("https://www.cpac.ca/search?programId=50"), Some(("programId=50".into(), false, false)));
        assert_eq!(listing("https://www.cpac.ca/rechercher?key=hudson&type=all"), Some(("key=hudson".into(), true, false)));
        assert!(!matches("https://www.cpac.ca/"));
    }

    #[test]
    fn parsing() {
        let d = json!({"episodeId": "x", "url_en_s": "/hp/episode/a?id=x", "title_en_t": " T ", "videoDuration": "00:53:36"});
        let e = episode_entry(&d, false).unwrap();
        assert_eq!(e.url, "https://www.cpac.ca/hp/episode/a?id=x");
        assert_eq!(e.title.as_deref(), Some("T"));
        assert_eq!(e.duration, Some(3216.0));
        let p = r#"<a href="/public-record/episode/c?id=2d7c747a-6def-4022-8356-22f826f5a596">a</a><a href="/public-record/episode/c?id=2d7c747a-6def-4022-8356-22f826f5a596">b</a>"#;
        assert_eq!(search_links(p).len(), 1);
    }
}
