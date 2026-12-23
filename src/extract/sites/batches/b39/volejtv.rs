//! Volej.TV, Czech volleyball (yt-dlp's VolejTV `volejtv:match`, VolejTVClubPlaylist `volejtv:club`,
//! VolejTVCategoryPlaylist `volejtv:category`): `volej.tv/match/<id>` is one match recording (MP4 files in four
//! bitrates from the site's API), `volej.tv/klub/<id>` a club's matches and `volej.tv/kategorie/<slug>` a
//! competition's matches, both paged from the API (newest first).

use super::common::{link, playlist, rx};
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

const API: &str = "https://api-volejtv-prod.apps.okd4.devopsie.cloud/api";
const MAX_PAGES: u64 = 200;
/// Matches per API page: yt-dlp asks for 6 (clubs) or 10 (categories) like the site; the API takes up to 50, so a
/// long category needs a fifth of the calls.
const PAGE: u64 = 50;

#[derive(Debug, PartialEq)]
enum Kind {
    Match(String),
    Club(String),
    Category(String),
}

fn parse(url: &str) -> Option<Kind> {
    let c = rx(r"^https?://volej\.tv/(match|klub|kategorie)/([^/$?#]+)").captures(url)?;
    let id = c[2].to_string();
    let numeric = id.chars().all(|c| c.is_ascii_digit());
    match &c[1] {
        "match" if numeric => Some(Kind::Match(id)),
        "klub" if numeric => Some(Kind::Club(id)),
        "kategorie" => Some(Kind::Category(id)),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

fn height_of(tbr: &str) -> Option<u32> {
    Some(match tbr {
        "6000" => 1080,
        "2400" => 720,
        "1500" => 480,
        "800" => 360,
        _ => return None,
    })
}

fn match_formats(data: &Value) -> Vec<Format> {
    data["videos"][0]["qualities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|q| {
            let u = q["cloud_front_path"].as_str().filter(|u| u.starts_with("http"))?;
            let quality = jstr(q, &["quality"]).unwrap_or_default();
            let id = jstr(q, &["id"]).unwrap_or_else(|| quality.clone());
            let mut f = Format::http(&id, u, "mp4");
            f.tbr = quality.parse().ok();
            f.height = height_of(&quality);
            Some(f)
        })
        .collect()
}

/// `CBU-LVI (2026-12-19)`: the teams' short names (without the `FIN` placeholder when there are more than two)
/// and the match day.
fn match_title(data: &Value, ts: Option<i64>) -> String {
    let mut teams: Vec<String> = Vec::new();
    for t in data["teams"].as_array().into_iter().flatten() {
        if let Some(s) = t["shortcut"].as_str() {
            if !teams.iter().any(|x| x == s) {
                teams.push(s.to_string());
            }
        }
    }
    if teams.len() > 2 {
        teams.retain(|t| t != "FIN");
    }
    let day = ts.map(date_from_unix).map(|d| format!("({}-{}-{})", &d[0..4], &d[4..6], &d[6..8]));
    [Some(teams.join("-")).filter(|s| !s.is_empty()), day].into_iter().flatten().collect::<Vec<_>>().join(" ")
}

async fn match_media(http: &Http, id: &str, url: &str) -> Result<Extracted> {
    let data = http.get_json(&format!("{API}/match/{id}"), &[]).await?;
    let formats = match_formats(&data);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Volej.TV: this match has no recording"));
    }
    let ts = jstr(&data, &["match_time"]).and_then(|t| unix_from_iso(&t));
    let title = match_title(&data, ts);
    Ok(Extracted::Video(Media {
        id: id.into(),
        title: if title.is_empty() { format!("Volej.TV match {id}") } else { title },
        extractor: "volejtv:match".into(),
        webpage_url: url.into(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        channel: jstr(&data, &["competition_name"]),
        thumbnail: jstr(&data, &["poster"]).filter(|p| p.starts_with("http")),
        tags: jstr(&data, &["category", "title"]).into_iter().collect(),
        formats,
        ..Default::default()
    }))
}

/// Every match of a paged listing (`match/<filter>/<id>?page=N&take=K&order=DESC`), as match links.
async fn paged(http: &Http, filter: &str, id: &str, take: u64) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut pages = 1;
    let mut page = 1;
    while page <= pages.min(MAX_PAGES) {
        let data = http.get_json(&format!("{API}/match/{filter}/{id}?page={page}&take={take}&order=DESC"), &[]).await?;
        if page == 1 {
            pages = data["meta"]["pageCount"].as_u64().ok_or_else(|| ExtractError::parse("Volej.TV: no page count"))?;
        }
        out.extend(data["data"].as_array().into_iter().flatten().filter_map(|m| jstr(m, &["id"])).map(|i| format!("https://volej.tv/match/{i}")));
        page += 1;
    }
    Ok(out)
}

fn category_of(categories: &Value, slug: &str) -> Option<(String, String)> {
    categories.as_array()?.iter().find(|c| c["slug"].as_str() == Some(slug)).and_then(|c| Some((jstr(c, &["id"])?, jstr(c, &["title"])?)))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match parse(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Match(id) => match_media(http, &id, url).await,
        Kind::Club(id) => {
            let title = http.get_json(&format!("{API}/team/show/{id}"), &[]).await.ok().and_then(|t| jstr(&t, &["title"]));
            let links = paged(http, "by-team-id-paginated", &id, PAGE).await?;
            Ok(playlist("volejtv:club", &id, title, url, links.iter().map(|u| link(u)).collect()))
        }
        Kind::Category(slug) => {
            let cats = http.get_json(&format!("{API}/category"), &[]).await?;
            let (cid, title) = category_of(&cats, &slug).ok_or_else(|| ExtractError::new("NOT_FOUND", format!("Volej.TV: no category {slug}")))?;
            let links = paged(http, "by-category-id-paginated", &cid, PAGE).await?;
            Ok(playlist("volejtv:category", &slug, Some(title), url, links.iter().map(|u| link(u)).collect()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::common::civil_unix;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(parse("https://volej.tv/match/270579"), Some(Kind::Match("270579".into())));
        assert_eq!(parse("https://volej.tv/klub/1173"), Some(Kind::Club("1173".into())));
        assert_eq!(parse("https://volej.tv/kategorie/chance-cesky-pohar"), Some(Kind::Category("chance-cesky-pohar".into())));
        assert!(!matches("https://volej.tv/match/abc"));
        assert!(!matches("https://volej.tv/"));
    }

    #[test]
    fn match_data() {
        let d = json!({"teams": [{"shortcut": "CBU"}, {"shortcut": "FIN"}, {"shortcut": "LVI"}, {"shortcut": "CBU"}],
            "videos": [{"qualities": [{"id": 15616, "quality": "800", "cloud_front_path": "https://vtv-prd-v.b-cdn.net/a_800.mp4"},
                {"id": 15619, "quality": "6000", "cloud_front_path": "https://vtv-prd-v.b-cdn.net/a_6000.mp4"}, {"id": 1, "quality": "x", "cloud_front_path": null}]}]});
        let f = match_formats(&d);
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].format_id.as_str(), f[0].height, f[0].tbr), ("15616", Some(360), Some(800.0)));
        assert_eq!(f[1].height, Some(1080));
        assert_eq!(match_title(&d, civil_unix(2026, 12, 19, 17, 0, 0)), "CBU-LVI (2026-12-19)");
        let cats = json!([{"id": 1, "slug": "cez-extraliga-muzi", "title": "ČEZ Extraliga muži"}, {"id": 7, "slug": "chance-cesky-pohar", "title": "Chance Český pohár"}]);
        assert_eq!(category_of(&cats, "chance-cesky-pohar"), Some(("7".into(), "Chance Český pohár".into())));
    }
}
