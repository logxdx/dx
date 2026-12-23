//! America's Test Kitchen, Cook's Country and Cook's Illustrated: episodes and videos
//! (`americastestkitchen.com/[cookscountry/|cooksillustrated/]episode/<n>-<slug>`, `/videos/<n>-<slug>`, and the same
//! on cookscountry.com / cooksillustrated.com) through the site's API, played from Zype; season pages
//! (`/episodes/season-<n>`) and a show's front page (every season) as playlists.

use super::common::{get_status, re, set_time, zype_media};
use crate::extract::util::{html_unescape, jstr, unix_from_iso, url_join};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use std::sync::OnceLock;

/// The site's public Zype player key (in its player embed).
const ZYPE_KEY: &str = "jZ9GUhRmxcPvX7M3SlfejB6Hle9jyHTdk2jVxG7wOHPLODgncEKVdPYBhuz9iWXQ";

/// (`episode` or `videos`, numeric id).
fn video(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(?:americastestkitchen|cooks(?:country|illustrated))\.com/(?:cooks(?:country|illustrated)/)?(episode|videos)/(\d+)")
        .captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

/// (show path, show title, season) of a season or show page.
fn season(url: &str) -> Option<(&'static str, &'static str, Option<u32>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^https?://(?:www\.)?(americastestkitchen|cookscountry|cooksillustrated)\.com(?:/(cookscountry|cooksillustrated))?(?:/episodes(?:/browse)?/season[-_](\d+))?/?(?:[?#]|$)",
    )
    .captures(url)?;
    let (path, title) = match c.get(2).map(|m| m.as_str()).unwrap_or(&c[1]) {
        "americastestkitchen" => ("", "America's Test Kitchen"),
        "cookscountry" => ("/cookscountry", "Cook's Country"),
        _ => ("/cooksillustrated", "Cook's Illustrated"),
    };
    Some((path, title, c.get(3).and_then(|s| s.as_str().parse().ok())))
}

pub fn matches(url: &str) -> bool {
    video(url).is_some() || season(url).is_some()
}

/// The episode links of a season page, once each: (path, id, title).
fn season_entries(html: &str) -> Vec<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let mut out: Vec<(String, String, String)> = Vec::new();
    for c in re(&RE, r#"<a [^>]*\bhref="(/(?:cookscountry/|cooksillustrated/)?episode/(\d+)-[^"]+)"[^>]*>\s*<h3[^>]*>([^<]+)</h3>"#).captures_iter(html) {
        if !out.iter().any(|e| e.0 == c[1]) {
            out.push((c[1].to_string(), c[2].to_string(), html_unescape(c[3].trim())));
        }
    }
    out
}

/// One season's episodes; `None` when the season doesn't exist.
async fn fetch_season(http: &Http, show_path: &str, n: u32) -> Result<Option<Vec<Entry>>> {
    let u = format!("https://www.americastestkitchen.com{show_path}/episodes/season-{n}");
    let (status, final_url, html) = get_status(http, &u, &[]).await?;
    if status == 404 || !final_url.contains(&format!("season-{n}")) {
        return Ok(None);
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("America's Test Kitchen: season {n} answered {status}")));
    }
    Ok(Some(
        season_entries(&html)
            .into_iter()
            .map(|(path, id, title)| Entry { url: url_join("https://www.americastestkitchen.com", &path), id: Some(id), title: Some(title), ..Default::default() })
            .collect(),
    ))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((kind, id)) = video(url) {
        let is_episode = kind == "episode";
        let api = format!("https://www.americastestkitchen.com/api/v6/{}/{id}", if is_episode { "episodes" } else { "videos" });
        let r = http.get_json(&api, &[]).await.map_err(|e| match e.code {
            "NOT_FOUND" => ExtractError::unavailable("America's Test Kitchen: video not found"),
            _ => e,
        })?;
        let v = if is_episode { &r["video"] } else { &r };
        let ep = if is_episode { &r } else { &r["episode"] };
        let zype = jstr(v, &["zypeId"]).or_else(|| jstr(&r, &["zypeId"])).ok_or_else(|| {
            if r["paywall"].as_bool() == Some(true) {
                ExtractError::login("America's Test Kitchen: this video is for members (try --cookies)")
            } else {
                ExtractError::unavailable("America's Test Kitchen: no video for this page")
            }
        })?;
        let mut m = zype_media(http, &zype, ZYPE_KEY, "AmericasTestKitchen", url).await?;
        if let Some(d) = jstr(v, &["description"]).filter(|d| !d.is_empty()) {
            m.description = Some(super::common::clean_html(&d));
        }
        if let Some(show) = jstr(ep, &["show", "title"]) {
            m.channel = Some(show);
        }
        let published = jstr(v, &["publishDate"]).or_else(|| m.timestamp.is_none().then(|| jstr(&r, &["publishDate"])).flatten());
        set_time(&mut m, published.and_then(|d| unix_from_iso(&d)));
        return Ok(Extracted::Video(m));
    }
    let (show_path, show_title, n) = season(url).ok_or_else(|| ExtractError::unsupported(url))?;
    if let Some(n) = n {
        let entries = fetch_season(http, show_path, n).await?.ok_or_else(|| ExtractError::unavailable(format!("America's Test Kitchen: no season {n}")))?;
        return Ok(Extracted::Playlist(Playlist {
            id: format!("season_{n}"),
            title: format!("Season {n}"),
            extractor: "AmericasTestKitchenSeason".into(),
            webpage_url: url.into(),
            entries,
            ..Default::default()
        }));
    }
    let mut entries = Vec::new();
    for n in 1..=80 {
        match fetch_season(http, show_path, n).await? {
            Some(e) if !e.is_empty() => entries.extend(e),
            _ => break,
        }
    }
    Ok(Extracted::Playlist(Playlist {
        id: if show_path.is_empty() { "americastestkitchen".into() } else { show_path.trim_start_matches('/').into() },
        title: show_title.into(),
        extractor: "AmericasTestKitchenSeason".into(),
        webpage_url: url.into(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video("https://www.americastestkitchen.com/episode/582-weeknight-japanese-suppers"), Some(("episode".into(), "582".into())));
        assert_eq!(video("https://www.americastestkitchen.com/cooksillustrated/videos/4478-beef-wellington"), Some(("videos".into(), "4478".into())));
        assert!(video("https://www.cookscountry.com/episode/564-when-only-chocolate-will-do").is_some());
        assert_eq!(season("https://www.americastestkitchen.com/episodes/season-26"), Some(("", "America's Test Kitchen", Some(26))));
        assert_eq!(season("https://www.americastestkitchen.com/cookscountry/episodes/season-12"), Some(("/cookscountry", "Cook's Country", Some(12))));
        assert_eq!(season("https://www.cookscountry.com/episodes/browse/season_12"), Some(("/cookscountry", "Cook's Country", Some(12))));
        assert_eq!(season("https://www.americastestkitchen.com/"), Some(("", "America's Test Kitchen", None)));
        assert_eq!(season("https://www.americastestkitchen.com/cooksillustrated/"), Some(("/cooksillustrated", "Cook's Illustrated", None)));
        assert!(!matches("https://www.americastestkitchen.com/recipes/123-x"));
        let html = r#"<a href="/episode/106-crisps" class="x"><h3 class="y">Crisps &amp; Cobblers</h3></a><a href="/episode/106-crisps"><h3>Again</h3></a>"#;
        assert_eq!(season_entries(html), vec![("/episode/106-crisps".to_string(), "106".to_string(), "Crisps & Cobblers".to_string())]);
    }
}
