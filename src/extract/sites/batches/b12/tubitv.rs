//! Tubi (free, ad-supported; US, Canada, Australia and a few other markets): movies and episodes
//! (`tubitv.com/movies|tv-shows|video/<id>`) from the page's `window.__data`, and series (`/series/<id>/<slug>`,
//! optionally one season) from its query state. Visitors elsewhere are sent to a GDPR notice (GEO_BLOCKED).

use crate::extract::util::{abs_url, host, json_at, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle, Thumbnail};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

fn video_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?tubitv\.com/(?:[a-z]{2}-[a-z]{2}/)?(?P<type>video|movies|tv-shows)/(?P<id>\d+)").unwrap())
}
fn show_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https?://(?:www\.)?tubitv\.com/series/\d+/(?P<show>[^/?#]+)(?:/season-(?P<season>\d+))?").unwrap())
}

pub fn matches(url: &str) -> bool {
    video_re().is_match(url) || show_re().is_match(url)
}

/// The JS object assigned after `marker`, read as JSON (`undefined` and `!0`/`!1` mapped).
fn js_object(page: &str, marker: &Regex) -> Option<Value> {
    let start = marker.find(page)?.end();
    if let Some(v) = json_at(page, start) {
        return Some(v);
    }
    static FIX: OnceLock<Regex> = OnceLock::new();
    let fix = FIX.get_or_init(|| Regex::new(r#"([:\[,])\s*(undefined|!0|!1)\b"#).unwrap());
    let tail = &page[start..];
    let fixed = fix.replace_all(tail, |c: &regex::Captures| {
        let v = match &c[2] {
            "!0" => "true",
            "!1" => "false",
            _ => "null",
        };
        format!("{}{v}", &c[1])
    });
    json_at(&fixed, 0)
}

async fn page(http: &Http, url: &str) -> Result<String> {
    let (final_url, page) = http.get_text(url, &[]).await?;
    if host(&final_url).starts_with("gdpr.") || final_url.contains("/html5-ott") {
        return Err(ExtractError::new("GEO_BLOCKED", "Tubi: not available in your country (it serves the US, Canada, Australia and a few other markets)"));
    }
    Ok(page)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some(c) = show_re().captures(url) {
        return show(http, url, &c["show"], c.name("season").map(|m| m.as_str())).await;
    }
    let c = video_re().captures(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (kind, id) = (c["type"].to_string(), c["id"].to_string());
    let page = page(http, &format!("https://tubitv.com/{kind}/{id}/")).await?;
    static DATA: OnceLock<Regex> = OnceLock::new();
    let data = js_object(&page, DATA.get_or_init(|| Regex::new(r"window\.__data\s*=").unwrap())).ok_or_else(|| ExtractError::parse("Tubi: no page data"))?;
    let video = data["video"]["byId"].get(&id).cloned().ok_or_else(|| ExtractError::unavailable("Tubi: this title is not in the page data"))?;
    media_from_video(&video, &id, url).map(Extracted::Video)
}

const DRM_TYPES: &[&str] = &["hlsv6_widevine", "hlsv6_widevine_nonclearlead", "hlsv6_playready_psshv0", "hlsv6_fairplay", "dash_widevine", "dash_widevine_nonclearlead"];

fn media_from_video(v: &Value, id: &str, url: &str) -> Result<Media> {
    let mut formats = Vec::new();
    let mut drm = false;
    for r in v["video_resources"].as_array().into_iter().flatten() {
        let Some(m) = jstr(r, &["manifest", "url"]).filter(|u| u.starts_with("http")) else { continue };
        let kind = jstr(r, &["type"]).unwrap_or_default();
        match kind.as_str() {
            "dash" => formats.push(Format::dash("dash", &m)),
            "hlsv3" | "hlsv6" => formats.push(Format::hls(&kind, &m)),
            k if DRM_TYPES.contains(&k) => drm = true,
            _ => {}
        }
    }
    if formats.is_empty() {
        if drm {
            return Err(ExtractError::drm("Tubi"));
        }
        return Err(ExtractError::unavailable("Tubi: this content is currently unavailable"));
    }
    let title = jstr(v, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| id.to_string());
    let mut subtitles: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    for s in v["subtitles"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]) else { continue };
        let u = abs_url(&u);
        let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "srt".into());
        subtitles.entry(jstr(s, &["lang"]).unwrap_or_else(|| "English".into())).or_default().push(Subtitle { url: u, ext, name: None });
    }
    let thumbnails: Vec<Thumbnail> = v["thumbnails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str())
        .map(|t| Thumbnail { url: abs_url(t), width: None, height: None })
        .collect();
    Ok(Media {
        id: id.to_string(),
        title,
        extractor: "tubitv".into(),
        webpage_url: url.into(),
        description: jstr(v, &["description"]),
        duration: crate::extract::util::jnum(v, &["duration"]),
        uploader_id: jstr(v, &["publisher_id"]),
        tags: v["tags"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        thumbnail: thumbnails.first().map(|t| t.url.clone()),
        thumbnails,
        subtitles,
        formats,
        ..Default::default()
    })
}

async fn show(http: &Http, url: &str, show: &str, season: Option<&str>) -> Result<Extracted> {
    let page = page(http, url).await?;
    static STATE: OnceLock<Regex> = OnceLock::new();
    let state = js_object(&page, STATE.get_or_init(|| Regex::new(r"window\.__REACT_QUERY_STATE__\s*=").unwrap())).ok_or_else(|| ExtractError::parse("Tubi: no series data"))?;
    let data = state["queries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|q| &q["state"]["data"])
        .find(|d| d["seasons"][0].is_object())
        .ok_or_else(|| ExtractError::parse("Tubi: no season data"))?;
    let entries = season_entries(data, season);
    let id = match season {
        Some(s) => format!("{show}-season-{s}"),
        None => show.to_string(),
    };
    Ok(Extracted::Playlist(Playlist {
        title: jstr(data, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "tubitv:series".into(),
        webpage_url: url.into(),
        entries,
        ..Default::default()
    }))
}

fn season_entries(data: &Value, season: Option<&str>) -> Vec<Entry> {
    let mut out = Vec::new();
    for s in data["seasons"].as_array().into_iter().flatten() {
        let num = jstr(s, &["number"]).or_else(|| s["number"].as_i64().map(|n| n.to_string()));
        if season.is_some() && num.as_deref() != season {
            continue;
        }
        for ep in s["episodes"].as_array().into_iter().flatten() {
            let Some(eid) = jstr(ep, &["id"]).or_else(|| ep["id"].as_i64().map(|n| n.to_string())) else { continue };
            out.push(Entry { url: format!("https://tubitv.com/tv-shows/{eid}/"), id: Some(eid), title: jstr(ep, &["title"]), ..Default::default() });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        for u in [
            "https://tubitv.com/movies/100004539/the-39-steps",
            "https://tubitv.com/tv-shows/554628/s01-e01-rise-of-the-snakes",
            "http://tubitv.com/video/283829/the_comedian_at_the_friday",
            "https://tubitv.com/movies/560057/penitentiary?start=true",
            "https://tubitv.com/es-mx/tv-shows/477363/s01-e03-jacob-dos-dos-y-la-tarjets-de-hockey-robada",
        ] {
            assert!(video_re().is_match(u), "{u}");
        }
        let c = show_re().captures("https://tubitv.com/series/300000435/the-saddle-club/season-2").unwrap();
        assert_eq!((&c["show"], c.name("season").map(|m| m.as_str())), ("the-saddle-club", Some("2")));
        assert!(show_re().is_match("https://tubitv.com/series/3936/the-joy-of-painting-with-bob-ross?start=true"));
        assert!(!matches("https://tubitv.com/category/featured"));
    }

    #[test]
    fn page_data() {
        let page = r#"<script>window.__data={"video":{"byId":{"1":{"title":"S01:E01 - X","has_trailer":!0,"x":undefined,"video_resources":[{"type":"hlsv3","manifest":{"url":"https://a/m.m3u8"}},{"type":"hlsv6_widevine","manifest":{"url":"https://a/w.m3u8"}}],"subtitles":[{"lang":"English","url":"//s/e.srt"}],"thumbnails":["//t/a.jpg"]}}}};</script>"#;
        let re = Regex::new(r"window\.__data\s*=").unwrap();
        let d = js_object(page, &re).unwrap();
        let m = media_from_video(&d["video"]["byId"]["1"], "1", "u").unwrap();
        assert_eq!(m.formats.len(), 1);
        assert_eq!(m.subtitles["English"][0].url, "https://s/e.srt");
        assert_eq!(m.thumbnail.as_deref(), Some("https://t/a.jpg"));
        let drm = json!({"video_resources": [{"type": "dash_widevine", "manifest": {"url": "https://a/w.mpd"}}]});
        assert_eq!(media_from_video(&drm, "2", "u").unwrap_err().code, "DRM_PROTECTED");
        let s = json!({"seasons": [{"number": "1", "episodes": [{"id": "11"}, {"id": "12"}]}, {"number": "2", "episodes": [{"id": "21"}]}]});
        assert_eq!(season_entries(&s, None).len(), 3);
        assert_eq!(season_entries(&s, Some("2"))[0].url, "https://tubitv.com/tv-shows/21/");
    }
}
