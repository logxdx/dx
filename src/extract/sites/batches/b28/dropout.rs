//! Dropout (`watch.dropout.tv/[<series>/season:<n>/]videos/<slug>`): a Vimeo OTT site; an episode page names its
//! `embed.vhx.tv` player, played by dx's VHX extractor with the page's title, series and episode numbers. Episodes
//! are for subscribers: without the `_session` cookie of a subscribed account (`--cookies`) the page is the
//! sign-up wall (LOGIN_REQUIRED). A series page (`watch.dropout.tv/<series>[/season:<n>]`) lists one season's
//! episodes (season 1 when none is named), page by page.

use super::common::{attrs, clean_html, get_status, page, re};
use crate::extract::sites::vhx;
use crate::extract::util::{html_unescape, smuggle_referer};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use std::sync::OnceLock;

fn video_slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:watch\.)?dropout\.tv/(?:[^/?#]+/)*videos/([^/?#]+)/?(?:[?#]|$)").captures(url).map(|c| c[1].to_string())
}

/// (series slug, season number) of a series page.
fn season(url: &str) -> Option<(String, Option<u32>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:watch\.)?dropout\.tv/([^/$&?#]+)(?:/?$|/season:([0-9]+)/?$)").captures(url)?;
    Some((c[1].to_string(), c.get(2).and_then(|s| s.as_str().parse().ok())))
}

pub fn matches(url: &str) -> bool {
    video_slug(url).is_some() || season(url).is_some()
}

/// The inner HTML of the first element whose class list has `class` (up to the next close of its tag).
fn by_class<'a>(html: &'a str, class: &str) -> Option<&'a str> {
    let re = regex::Regex::new(&format!(r#"(?s)<(\w+)[^>]*\bclass="[^"]*\b{}\b[^"]*"[^>]*>"#, regex::escape(class))).ok()?;
    let c = re.captures(html)?;
    let start = c.get(0)?.end();
    let end = start + html[start..].find(&format!("</{}>", &c[1]))?;
    Some(&html[start..end])
}

/// (title, series, season, episode) from the page's `watch-info` block.
fn watch_info(html: &str) -> (Option<String>, Option<String>, Option<u32>, Option<u32>) {
    let info = html.find(r#"id="watch-info""#).map(|i| &html[i..]).unwrap_or("");
    let title = by_class(info, "video-title").map(clean_html).filter(|t| !t.is_empty());
    let series = by_class(info, "series-title").map(clean_html).filter(|t| !t.is_empty());
    let se = by_class(info, "badges-container").map(clean_html).unwrap_or_default();
    static SEASON: OnceLock<regex::Regex> = OnceLock::new();
    static EPISODE: OnceLock<regex::Regex> = OnceLock::new();
    let s = re(&SEASON, r"Season (\d+),").captures(&se).and_then(|c| c[1].parse().ok());
    let e = re(&EPISODE, r"Episode (\d+)").captures(&se).and_then(|c| c[1].parse().ok());
    (title, series, s, e)
}

fn embed_url(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"embed_url:\s*["']([^"']+)["']"#).captures(html).map(|c| html_unescape(&c[1]))
}

async fn episode(http: &Http, url: &str, slug: &str) -> Result<Extracted> {
    let (page_url, html) = page(http, url, "Dropout").await?;
    if html.contains(r#"<div id="watch-unauthorized""#) {
        return Err(ExtractError::login(if http.has_cookies_for(url) {
            "Dropout: this account isn't subscribed (or the cookies have expired)"
        } else {
            "Dropout: episodes are for subscribers; pass --cookies from a signed-in browser session"
        }));
    }
    let embed = embed_url(&html).ok_or_else(|| ExtractError::parse("Dropout: no player on this page"))?;
    let Extracted::Video(mut m) = vhx::extract(http, &smuggle_referer(&embed, "https://watch.dropout.tv")).await? else {
        return Err(ExtractError::parse("Dropout: the player gave no video"));
    };
    // dx has no season/episode fields; the numbers are only read by the tests of the page layout.
    let (title, series, _, _) = watch_info(&html);
    if let Some(t) = title {
        m.title = t;
    }
    m.channel = series.or(m.channel);
    m.extractor = "Dropout".into();
    m.webpage_url = page_url;
    if m.id.is_empty() {
        m.id = slug.to_string();
    }
    Ok(Extracted::Video(m))
}

/// The episode links of one page of a season listing.
fn season_items(html: &str) -> Vec<Entry> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r#"<a\b[^>]*\bclass="[^"]*\bbrowse-item-link\b[^"]*"[^>]*>"#)
        .find_iter(html)
        .filter_map(|m| {
            let a = attrs(m.as_str());
            let href = a.get("href")?.clone();
            let label = a.get("data-track-event-properties").and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok()).and_then(|v| v["label"].as_str().map(str::to_string));
            Some(Entry { id: href.rsplit('/').next().map(str::to_string), url: href, title: label, ..Default::default() })
        })
        .collect()
}

async fn series(http: &Http, url: &str, slug: &str, number: Option<u32>) -> Result<Extracted> {
    let base = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/').to_string();
    let n = number.unwrap_or(1);
    let mut entries: Vec<Entry> = Vec::new();
    for p in 1..=100 {
        let (status, _, html) = get_status(http, &format!("{base}?page={p}"), &[]).await?;
        if status == 404 && p == 1 {
            return Err(ExtractError::unavailable("Dropout: series not found"));
        }
        let items: Vec<Entry> = season_items(&html).into_iter().filter(|e| !entries.iter().any(|x| x.url == e.url)).collect();
        if status >= 400 || items.is_empty() {
            break;
        }
        entries.extend(items);
    }
    let title = slug.split('-').map(|w| {
        let mut c = w.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    });
    Ok(Extracted::Playlist(Playlist {
        id: format!("{slug}-season-{n}"),
        title: format!("{} - Season {n}", title.collect::<Vec<_>>().join(" ")),
        extractor: "DropoutSeason".into(),
        webpage_url: url.to_string(),
        uploader: None,
        entries,
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(slug) = video_slug(url) {
        return episode(http, url, &slug).await;
    }
    let (slug, n) = season(url).ok_or_else(|| ExtractError::unsupported(url))?;
    series(http, url, &slug, n).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(video_slug("https://watch.dropout.tv/game-changer/season:2/videos/yes-or-no").as_deref(), Some("yes-or-no"));
        assert_eq!(video_slug("https://watch.dropout.tv/videos/misfits-magic-holiday-special").as_deref(), Some("misfits-magic-holiday-special"));
        assert_eq!(season("https://watch.dropout.tv/dimension-20-fantasy-high/season:1"), Some(("dimension-20-fantasy-high".into(), Some(1))));
        assert_eq!(season("https://watch.dropout.tv/dimension-20-shriek-week"), Some(("dimension-20-shriek-week".into(), None)));
        assert_eq!(season("https://watch.dropout.tv/game-changer/season:2/videos/yes-or-no"), None);
        let html = r#"<div id="watch-info"><h3 class="secondary series-title x"> <a href="/game-changer"> Game Changer </a> </h3>
            <h1 class="head video-title"> <strong>Yes or No</strong> </h1>
            <h5 class="text site-font-secondary-color badges-container"> <a href="x"> Season 2, Episode 6 </a> &bull; 19m </h5></div>
            embed_url: "https://embed.vhx.tv/videos/738153?api=1&amp;autoplay=1""#;
        assert_eq!(watch_info(html), (Some("Yes or No".into()), Some("Game Changer".into()), Some(2), Some(6)));
        assert_eq!(embed_url(html).as_deref(), Some("https://embed.vhx.tv/videos/738153?api=1&autoplay=1"));
        let list = r#"<a href="https://watch.dropout.tv/s/season:1/videos/the-club-fair" class="browse-item-link" data-track-event-properties="{&quot;label&quot;:&quot;The Club Fair&quot;}">"#;
        let e = season_items(list);
        assert_eq!(e[0].title.as_deref(), Some("The Club Fair"));
        assert_eq!(e[0].id.as_deref(), Some("the-club-fair"));
    }
}
