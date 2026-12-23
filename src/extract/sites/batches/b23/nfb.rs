//! The National Film Board of Canada (nfb.ca, and onf.ca in French): films (`/film/<slug>/`), series episodes
//! (`/series/<series>/season<n>/<episode>/`, `/serie/<series>/saison<n>/...`) and series (`/series/<series>/`, a
//! playlist of its episodes). The page's JSON-LD and data layer give the metadata; its embedded player
//! (`/film/<slug>/embed/player/`) carries the player options with the HLS manifest and, for some films, a described
//! video (audio description) track. Some films play only in Canada.

use super::common::{get_status, re};
use crate::extract::util::{html_unescape, json_after_re, json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

/// (site, `film`/`series`/`serie`, path after it) of a film or episode link.
fn video(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(nfb|onf)\.ca/(?:(film)/([^/?#&]+)|(series?)/([^/?#&]+/s(?:ea|ai)son\d+/[^/?#&]+))").captures(url)?;
    let (kind, path) = match c.get(2) {
        Some(k) => (k.as_str(), &c[3]),
        None => (&c[4], &c[5]),
    };
    Some((c[1].to_string(), kind.to_string(), path.to_string()))
}

/// (site, `series`/`serie`, series slug) of a series link.
fn series(url: &str) -> Option<(String, String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(nfb|onf)\.ca/(series?)/([^/?#&]+)/?(?:[?#]|$)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string(), c[3].to_string()))
}

pub fn matches(url: &str) -> bool {
    video(url).is_some() || series(url).is_some()
}

/// The `'nfb_version_<key>': '<value>'` of the page's data layer.
fn data_layer(html: &str, key: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(r#"["']nfb_version_{key}["']\s*:\s*["']([^"']+)"#)).ok()?;
    re.captures(html).map(|c| html_unescape(&c[1]))
}

/// The player options of an embedded player page (`PLAYER_OPTIONS[...] =` or `IFRAME_OPTIONS =`).
fn player_options(html: &str) -> Option<Value> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    json_after_re(html, re(&RE, r"window\.(?:PLAYER_OPTIONS\[[^\]]+\]|IFRAME_OPTIONS)\s*=\s*"))
}

/// The link of the page's embedded player: its JSON-LD `embedUrl` (the site pads its host with spaces) or `og:video`.
fn embed_url(html: &str, ld: Option<&Value>) -> Option<String> {
    ld.and_then(|l| jstr(l, &["embedUrl"]))
        .or_else(|| meta(html, &["og:video:url", "og:video", "twitter:player"]))
        .map(|u| u.split_whitespace().collect::<String>())
        .filter(|u| u.starts_with("https://") && u.contains("/embed/"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((site, kind, slug)) = series(url) {
        return series_playlist(http, url, &site, &kind, &slug).await;
    }
    let (site, kind, path) = video(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let mut path = path.trim_end_matches("/embed/player").to_string();
    let page_url = format!("https://www.{site}.ca/{kind}/{path}/");
    let (status, mut final_url, mut html) = get_status(http, &page_url, &[]).await?;
    // `.../season1/episode9/` links now land on the series page: its JSON-LD names the episode's own page.
    if status < 400 && kind != "film" && video(&final_url).is_none() {
        static NUM: OnceLock<regex::Regex> = OnceLock::new();
        let wanted = re(&NUM, r"s(?:ea|ai)son(\d+)/episode(\d+)$").captures(&path).and_then(|c| Some((c[1].parse::<u64>().ok()?, c[2].parse::<u64>().ok()?)));
        let found = wanted.and_then(|(s, e)| series_episodes(&html).into_iter().find(|x| x.0 == s && x.1 == e));
        let (_, _, _, ep_url) = found.ok_or_else(|| ExtractError::unavailable("NFB: episode not found"))?;
        let (_, u, h) = get_status(http, &ep_url, &[]).await?;
        (final_url, html) = (u, h);
        if let Some((_, _, p)) = video(&final_url) {
            path = p;
        }
    }
    if status == 404 {
        return Err(ExtractError::unavailable("NFB: page not found"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("NFB: the page answered {status}")));
    }
    let ld = json_ld(&html).into_iter().find(|v| {
        let t = &v["@type"];
        t == "VideoObject" || t == "Movie" || t.as_array().is_some_and(|a| a.iter().any(|x| x == "VideoObject" || x == "Episode"))
    });
    let embed = embed_url(&html, ld.as_ref()).unwrap_or_else(|| format!("https://www.{site}.ca/film/{}/embed/player/", path.rsplit('/').next().unwrap_or(&path)));
    let (_, player_html) = http.get_text(&embed, &[]).await?;
    let opts = player_options(&player_html).or_else(|| player_options(&html)).ok_or_else(|| ExtractError::parse("NFB: no player data"))?;
    let src = jstr(&opts, &["source"]).filter(|s| s.starts_with("http")).ok_or_else(|| {
        if player_html.to_ascii_lowercase().contains("not available in your") || opts["geoblocked"].as_bool() == Some(true) {
            ExtractError::new("GEO_BLOCKED", "NFB: this film plays only in Canada (try --proxy)")
        } else {
            ExtractError::unavailable("NFB: no stream for this film")
        }
    })?;
    let mut formats = vec![Format::hls("hls", &src)];
    if let Some(dv) = jstr(&opts, &["dvSource"]).filter(|s| s.starts_with("http")) {
        let mut f = Format::hls("dv", &dv);
        f.preference = Some(-2);
        f.format_note = Some("described video".into());
        formats.push(f);
    }
    let id = jstr(&opts, &["overlay", "url"])
        .and_then(|u| video(&u).map(|(_, _, p)| p))
        .unwrap_or_else(|| path.clone())
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let ld = ld.unwrap_or(Value::Null);
    let name = jstr(&ld, &["name"]).or_else(|| data_layer(&html, "title")).map(|t| html_unescape(&t));
    let series_name = jstr(&ld, &["partofSeries", "name"]).or_else(|| jstr(&ld, &["partOfSeries", "name"]));
    let title = match (&series_name, &name) {
        (Some(s), Some(n)) if kind != "film" => format!("{s} - {n}"),
        _ => name.clone().unwrap_or_else(|| id.clone()),
    };
    let ts = jstr(&ld, &["uploadDate"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "nfb".into(),
        webpage_url: url.into(),
        description: jstr(&ld, &["description"]).map(|d| html_unescape(&d)).or_else(|| meta(&html, &["og:description", "description"])),
        uploader: jstr(&ld, &["director", "0", "name"]).or_else(|| data_layer(&html, "creator")),
        channel: series_name,
        duration: data_layer(&html, "duration").and_then(|d| d.parse().ok()).or_else(|| jstr(&ld, &["duration"]).and_then(|d| parse_duration(&d))),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        thumbnail: jstr(&opts, &["poster"]).or_else(|| meta(&html, &["og:image"])),
        formats,
        ..Default::default()
    }))
}

/// The episodes a series page's JSON-LD lists: (season number, episode number, name, link).
fn series_episodes(html: &str) -> Vec<(u64, u64, String, String)> {
    let mut out = Vec::new();
    for ld in json_ld(html) {
        for season in ld["containsSeason"].as_array().into_iter().flatten() {
            let s = season["season_number"].as_u64().or(season["seasonNumber"].as_u64()).unwrap_or(1);
            let eps = season["episodes"].as_array().or(season["episode"].as_array());
            for e in eps.into_iter().flatten() {
                if let Some(u) = jstr(e, &["url"]).filter(|u| video(u).is_some()) {
                    out.push((s, e["episodeNumber"].as_u64().unwrap_or(0), jstr(e, &["name"]).map(|n| html_unescape(&n)).unwrap_or_default(), u));
                }
            }
        }
    }
    out
}

/// A series' episodes: the ones its JSON-LD lists.
async fn series_playlist(http: &Http, url: &str, site: &str, kind: &str, slug: &str) -> Result<Extracted> {
    let page_url = format!("https://www.{site}.ca/{kind}/{slug}/");
    let (status, _, html) = get_status(http, &page_url, &[]).await?;
    if status >= 400 {
        return Err(ExtractError::unavailable(format!("NFB: the series page answered {status}")));
    }
    let entries = series_episodes(&html)
        .into_iter()
        .map(|(_, _, name, u)| Entry {
            id: u.trim_end_matches('/').rsplit('/').next().map(str::to_string),
            title: Some(name).filter(|n| !n.is_empty()),
            url: u,
            ..Default::default()
        })
        .collect();
    let title = meta(&html, &["og:title"]).unwrap_or_else(|| slug.to_string());
    Ok(Extracted::Playlist(Playlist { id: slug.into(), title, extractor: "nfb:series".into(), webpage_url: url.into(), entries, ..Default::default() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video("https://www.nfb.ca/film/trafficopter/"), Some(("nfb".into(), "film".into(), "trafficopter".into())));
        assert_eq!(video("https://www.nfb.ca/film/afterlife/embed/player/").unwrap().2, "afterlife");
        assert_eq!(
            video("https://www.onf.ca/serie/direction-nord-la-montee-du-basketball-a-toronto/saison1/episode9/"),
            Some(("onf".into(), "serie".into(), "direction-nord-la-montee-du-basketball-a-toronto/saison1/episode9".into()))
        );
        assert!(video("https://www.nfb.ca/series/true-north-inside-the-rise-of-toronto-basketball/season1/true-north-episode1-the-roots-the-rise/").is_some());
        assert_eq!(series("https://www.onf.ca/serie/la-liste-des-choses-qui-existent-serie/").unwrap().2, "la-liste-des-choses-qui-existent-serie");
        assert!(series("https://www.nfb.ca/series/true-north/season1/episode1/").is_none());
        assert!(!matches("https://www.nfb.ca/channels/"));
    }

    #[test]
    fn page_data() {
        let player = r#"<script>window.IFRAME_OPTIONS = {"poster": "https://a/p.jpg", "source": "https://d/x.m3u8?Policy=1", "dvSource": null};</script>"#;
        let o = player_options(player).unwrap();
        assert_eq!(o["source"], "https://d/x.m3u8?Policy=1");
        let html = r#"<meta property="og:video:url" content="https://www.nfb.ca             /film/true-north-episode1/embed/player/" />"#;
        assert_eq!(embed_url(html, None).as_deref(), Some("https://www.nfb.ca/film/true-north-episode1/embed/player/"));
        assert_eq!(data_layer("'nfb_version_title': 'The Roots &amp; The Rise',", "title").as_deref(), Some("The Roots & The Rise"));
        let series = r#"<script type="application/ld+json">{"@type": "CreativeWorkSeries", "containsSeason": [{"season_number": 1, "episodes": [
            {"@type": "Episode", "name": "The Roots & The Rise", "episodeNumber": 1, "url": "https://www.nfb.ca/series/true-north/season1/true-north-episode1-the-roots/"}]}]}</script>"#;
        let eps = series_episodes(series);
        assert_eq!(eps.len(), 1);
        assert_eq!((eps[0].0, eps[0].1), (1, 1));
    }
}
