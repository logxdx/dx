//! EPIC ON (`epicon.in/movies/<slug>`, `/documentaries/<slug>`, `/tv-shows/<show>/<season>/<episode>`, and a show's
//! episodes at `/tv-shows/<show>`): the site's `/player?cid=<id>&type=<VIDEO|EPISODE>` endpoint (yt-dlp's
//! `/ajaxplayer/` POST is gone) gives the HLS stream and subtitles of free titles, and "Please subscribe" for the rest
//! (answered LOGIN_REQUIRED). Episode ids come from the page's `allEpisodesData`; the stream's CloudFront signed
//! cookies come from `/setCookiePlayer`, as the web player gets them.

use super::common::{find_all, search};
use crate::extract::util::{enc, html_unescape, jnum, jstr, json_after, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;

enum Kind {
    /// (slug, is an episode)
    Video(String, bool),
    Series(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "epicon.in" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [k, slug] if k == "documentaries" || k == "movies" => Some(Kind::Video(slug.clone(), false)),
        [k, _, _, slug] if k == "tv-shows" => Some(Kind::Video(slug.clone(), true)),
        [k, show] if k == "tv-shows" && !url.contains("season") => Some(Kind::Series(show.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

fn episodes(html: &str) -> Vec<Value> {
    json_after(html, "allEpisodesData =").and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

/// (content id, type, title, duration, thumbnail) of the title a page plays.
fn content(html: &str, slug: &str, episode: bool) -> Option<(String, &'static str, Option<String>, Option<f64>, Option<String>)> {
    if episode {
        let e = episodes(html).into_iter().find(|e| e["slug"].as_str() == Some(slug))?;
        let id = e["id"].as_u64().map(|n| n.to_string()).or_else(|| jstr(&e, &["id"]))?;
        return Some((id, "EPISODE", jstr(&e, &["title"]), jnum(&e, &["duration"]), jstr(&e, &["cover_image"])));
    }
    let tag = search(html, &[r#"(<div id="playVideo"[^>]*>)"#]);
    let attr = |name: &str| tag.as_deref().and_then(|t| search(t, &[&format!(r#"\b{name}="([^"]*)""#)])).map(|s| html_unescape(&s)).filter(|s| !s.is_empty());
    let id = attr("data-id").or_else(|| search(html, &[r#"class="mylist-icon iconclick" id="(\d+)"#]))?;
    Some((id, "VIDEO", attr("data-title"), attr("data-duration").and_then(|d| d.parse().ok()), None))
}

fn subtitles(payload: &Value) -> BTreeMap<String, Vec<Subtitle>> {
    let mut out: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in payload["subtitles"].as_array().into_iter().flatten() {
        let Some(src) = jstr(s, &["src"]).or_else(|| jstr(s, &["file"])).filter(|u| u.starts_with("http") || u.starts_with("//")) else { continue };
        let lang = jstr(s, &["language"]).or_else(|| jstr(s, &["lang"])).unwrap_or_else(|| "en".into());
        out.entry(lang).or_default().push(Subtitle { url: crate::extract::util::abs_url(&src), ext: "vtt".into(), name: jstr(s, &["label"]) });
    }
    out
}

async fn video(http: &Http, url: &str, slug: &str, episode: bool) -> Result<Extracted> {
    let (page_url, html) = http.get_text(url, &[]).await?;
    let (cid, ty, title, duration, thumb) = content(&html, slug, episode).ok_or_else(|| ExtractError::unavailable("EPIC ON: no video on this page"))?;
    let v = http
        .get_json(&format!("https://www.epicon.in/player?cid={cid}&type={ty}"), &[("X-Requested-With", "XMLHttpRequest"), ("Referer", &page_url)])
        .await?;
    let Some(stream) = jstr(&v, &["payload", "video_url"]).filter(|u| u.starts_with("http")) else {
        let msg = jstr(&v, &["message"]).unwrap_or_default();
        let low = msg.to_ascii_lowercase();
        if low.contains("subscribe") || low.contains("login") || low.starts_with("success") {
            if low.starts_with("success") {
                return Err(ExtractError::login("EPIC ON: this title is for subscribers only (a subscriber's --cookies are needed)"));
            }
            return Err(ExtractError::login(format!("EPIC ON: {msg} (a subscriber's --cookies are needed)")));
        }
        return Err(ExtractError::unavailable(format!("EPIC ON: {}", if msg.is_empty() { "no stream for this title" } else { &msg })));
    };
    // The web player asks `/setCookiePlayer` for the CloudFront signed cookies of the stream's folder first.
    // Its hls.js sends `access` and `x-auth-token` on every request; the AES key server wants them.
    let mut hls = Format::hls("hls", &stream).header("access", "allow").header("x-auth-token", "true");
    if let Ok((_, _, cookies)) = http
        .get_with_cookies(&format!("https://www.epicon.in/setCookiePlayer?videourl={}", enc(&stream)), &[("X-Requested-With", "XMLHttpRequest"), ("Referer", &page_url)])
        .await
    {
        let signed: Vec<&String> = cookies.iter().filter(|c| c.starts_with("CloudFront-")).collect();
        if !signed.is_empty() {
            hls = hls.header("Cookie", &signed.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("; "));
        }
    }
    Ok(Extracted::Video(Media {
        id: slug.to_string(),
        title: title.or_else(|| meta(&html, &["og:title"])).unwrap_or_else(|| slug.to_string()),
        extractor: "Epicon".into(),
        webpage_url: page_url,
        description: meta(&html, &["og:description", "description"]),
        thumbnail: thumb.or_else(|| meta(&html, &["og:image"])),
        duration: duration.filter(|d| *d > 0.0),
        subtitles: subtitles(&v["payload"]),
        formats: vec![hls],
        ..Default::default()
    }))
}

fn series_entries(html: &str, show: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = episodes(html)
        .iter()
        .filter_map(|e| {
            let path = jstr(e, &["url"])?;
            Some(Entry { url: format!("https://www.epicon.in/{}", path.trim_start_matches('/')), title: jstr(e, &["title"]), duration: jnum(e, &["duration"]), ..Default::default() })
        })
        .collect();
    if out.is_empty() {
        let mut paths = find_all(html, &format!(r#"ct-tray-url="(tv-shows/{}/[^"]+)"#, regex::escape(show)));
        if paths.is_empty() {
            paths = find_all(html, &format!(r#"href="https://www\.epicon\.in/(tv-shows/{}/season-[^/"]+/[^/"]+)""#, regex::escape(show)));
        }
        out = paths.into_iter().map(|p| Entry { url: format!("https://www.epicon.in/{p}"), ..Default::default() }).collect();
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Video(slug, episode) => video(http, url, &slug, episode).await,
        Kind::Series(show) => {
            let (page_url, html) = http.get_text(url, &[]).await?;
            let entries = series_entries(&html, &show);
            if entries.is_empty() {
                return Err(ExtractError::unavailable("EPIC ON: no episodes on this page"));
            }
            let title = search(&html, &[r#"id="playVideo"[^>]*\bdata-title="([^"]+)""#]).map(|t| html_unescape(&t)).unwrap_or_else(|| show.clone());
            Ok(Extracted::Playlist(Playlist { id: show, title, extractor: "EpiconSeries".into(), webpage_url: page_url, entries, ..Default::default() }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert!(matches!(kind("https://www.epicon.in/documentaries/air-battle-of-srinagar"), Some(Kind::Video(s, false)) if s == "air-battle-of-srinagar"));
        assert!(matches!(kind("https://www.epicon.in/movies/krit"), Some(Kind::Video(s, false)) if s == "krit"));
        assert!(matches!(kind("https://www.epicon.in/tv-shows/paapnaashini-ganga/season-1/vardaan"), Some(Kind::Video(s, true)) if s == "vardaan"));
        assert!(matches!(kind("https://www.epicon.in/tv-shows/1-of-something"), Some(Kind::Series(s)) if s == "1-of-something"));
        assert!(!matches("https://www.epicon.in/tv-shows/x/season-1"));
        assert!(!matches("https://www.epicon.in/movies"));
    }

    #[test]
    fn page_ids() {
        let movie = r#"<div id="playVideo" data-id="26047" data-type="VIDEO" data-lg="" data-title="Arunoday" data-duration="4875" content-order="0">"#;
        let (id, ty, title, dur, _) = content(movie, "arunoday", false).unwrap();
        assert_eq!((id.as_str(), ty, title.as_deref(), dur), ("26047", "VIDEO", Some("Arunoday"), Some(4875.0)));
        let show = r#"<script>allEpisodesData = [{"id":72710,"title":"E1 - The Talent","slug":"e1-the-talent","duration":1480,"url":"tv-shows\/bluetick\/season-1\/e1-the-talent"}];</script>"#;
        let (id, ty, ..) = content(show, "e1-the-talent", true).unwrap();
        assert_eq!((id.as_str(), ty), ("72710", "EPISODE"));
        let e = series_entries(show, "bluetick");
        assert_eq!(e[0].url, "https://www.epicon.in/tv-shows/bluetick/season-1/e1-the-talent");
        let v: Value = serde_json::from_str(r#"{"subtitles":[{"language":"en","label":"English","src":"https://s/x.vtt"}]}"#).unwrap();
        assert_eq!(subtitles(&v)["en"][0].url, "https://s/x.vtt");
    }
}
