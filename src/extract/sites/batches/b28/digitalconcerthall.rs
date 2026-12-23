//! The Berliner Philharmoniker's Digital Concert Hall (`digitalconcerthall.com/<lang>/concert/<id>`,
//! `/work/<id>-<part>`, `/film/<id>`): the public API describes a concert (its works and interviews, listed as a
//! playlist of `/work/` links) or a film; the streams API answers only for a signed-in subscriber. The site keeps its
//! sign-in in browser storage, not cookies, so the access token (`access_token_production` in the site's local
//! storage) is passed as `--add-header "Authorization: Bearer <token>"`. Without it: LOGIN_REQUIRED.

use super::common::{get_status, re, set_time};
use crate::extract::util::{jnum, jstr};
use crate::extract::{Chapter, Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Debug, PartialEq)]
struct Link {
    lang: String,
    kind: String,
    id: String,
    part: Option<usize>,
}

fn link(url: &str) -> Option<Link> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?digitalconcerthall\.com/([a-z]+)/(film|concert|work)/([0-9]+)-?([0-9]+)?").captures(url)?;
    Some(Link { lang: c[1].to_string(), kind: c[2].to_string(), id: c[3].to_string(), part: c.get(4).and_then(|p| p.as_str().parse().ok()) })
}

pub fn matches(url: &str) -> bool {
    link(url).is_some()
}

/// The `Authorization` header the user passed (`--add-header`), if any.
fn bearer(http: &Http) -> Option<String> {
    http.extra_headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("authorization")).map(|(_, v)| v.clone()).filter(|v| !v.trim().is_empty())
}

/// Values of an object or items of an array.
fn children(v: &Value) -> Vec<&Value> {
    match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(o) => o.values().collect(),
        _ => Vec::new(),
    }
}

fn stream_urls(info: &Value) -> Vec<String> {
    children(&info["channel"]).into_iter().flat_map(|c| children(&c["stream"])).filter_map(|s| jstr(s, &["url"])).filter(|u| u.starts_with("http")).collect()
}

fn abs(u: &str) -> String {
    if u.starts_with("//") {
        format!("https:{u}")
    } else {
        u.to_string()
    }
}

async fn item_media(http: &Http, item: &Value, lang: &str, kind: &str, url: &str, thumb: Option<&String>) -> Result<Media> {
    let id = jstr(item, &["id"]).unwrap_or_default();
    let Some(auth) = bearer(http) else {
        return Err(ExtractError::login(
            "Digital Concert Hall: streams are for signed-in subscribers; pass the site's access token (its local storage's \
             access_token_production) as --add-header \"Authorization: Bearer <token>\"",
        ));
    };
    let streams = jstr(item, &["_links", "streams", "href"]).map(|h| abs(&h)).ok_or_else(|| ExtractError::unavailable("Digital Concert Hall: no stream for this item"))?;
    let (status, _, body) = get_status(http, &streams, &[("Accept", "application/json"), ("Accept-Language", lang), ("Authorization", &auth)]).await?;
    if status == 401 || status == 403 {
        return Err(ExtractError::login("Digital Concert Hall: the access token was refused (expired, or no subscription)"));
    }
    if status >= 400 {
        return Err(ExtractError::new("HTTP_STATUS", format!("Digital Concert Hall: the streams API answered {status}")));
    }
    let info: Value = serde_json::from_str(&body).map_err(|_| ExtractError::parse("Digital Concert Hall: bad streams answer"))?;
    let formats: Vec<Format> = stream_urls(&info)
        .into_iter()
        .filter_map(|u| {
            if u.contains(".m3u8") {
                Some(Format::hls("hls", &u))
            } else if u.contains(".mpd") {
                Some(Format::dash("dash", &u))
            } else {
                None
            }
        })
        .collect();
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Digital Concert Hall: no playable stream"));
    }
    let chapters = if kind == "concert" {
        item["cuepoints"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let s = jnum(c, &["time"])?;
                Some(Chapter { start_time: s, end_time: s + jnum(c, &["duration"]).unwrap_or(0.0), title: jstr(c, &["text"]).unwrap_or_default() })
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut m = Media {
        title: jstr(item, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "DigitalConcertHall".into(),
        webpage_url: url.to_string(),
        uploader: jstr(item, &["name_composer"]),
        duration: jnum(item, &["duration_total"]),
        description: jstr(item, &["short_description"]).or_else(|| jstr(&info, &["short_description"])),
        thumbnail: thumb.cloned(),
        chapters,
        formats,
        ..Default::default()
    };
    set_time(&mut m, jnum(item, &["date", "published"]).map(|t| t as i64));
    Ok(m)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let l = link(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api_kind = if l.kind == "work" { "concert" } else { l.kind.as_str() };
    let (status, _, body) =
        get_status(http, &format!("https://api.digitalconcerthall.com/v2/{api_kind}/{}", l.id), &[("Accept", "application/json"), ("Accept-Language", &l.lang)]).await?;
    if status == 404 {
        return Err(ExtractError::unavailable("Digital Concert Hall: not found"));
    }
    let info: Value = serde_json::from_str(&body).map_err(|_| ExtractError::new("HTTP_STATUS", format!("Digital Concert Hall: the API answered {status}")))?;
    let thumb = children(&info["image"]).into_iter().find_map(|v| v.as_str()).map(|t| abs(t).replace("{width}", "0").replace("{height}", "0"));
    let items: Vec<&Value> = if l.kind == "film" { vec![&info] } else { children(&info["_embedded"]).into_iter().flat_map(children).collect() };
    let pick = match (l.kind.as_str(), l.part) {
        ("work", Some(p)) => Some(items.get(p.wrapping_sub(1)).copied().ok_or_else(|| ExtractError::unavailable("Digital Concert Hall: no such part"))?),
        _ if items.len() == 1 => Some(items[0]),
        _ => None,
    };
    if let Some(item) = pick {
        return Ok(Extracted::Video(item_media(http, item, &l.lang, &l.kind, url, thumb.as_ref()).await?));
    }
    let entries = items
        .iter()
        .filter_map(|it| {
            let id = jstr(it, &["id"])?;
            Some(Entry { url: format!("https://www.digitalconcerthall.com/{}/work/{id}", l.lang), title: jstr(it, &["title"]), duration: jnum(it, &["duration_total"]), id: Some(id), ..Default::default() })
        })
        .collect();
    let artists: Vec<String> = children(&info["_links"]["artist"]).into_iter().filter_map(|a| jstr(a, &["name"])).collect();
    Ok(Extracted::Playlist(Playlist {
        title: jstr(&info, &["title"]).unwrap_or_else(|| l.id.clone()),
        id: l.id,
        extractor: "DigitalConcertHall".into(),
        webpage_url: url.to_string(),
        uploader: (!artists.is_empty()).then(|| artists.join(", ")),
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(link("https://www.digitalconcerthall.com/en/concert/53201").unwrap().kind, "concert");
        let w = link("https://www.digitalconcerthall.com/en/work/53785-1").unwrap();
        assert_eq!((w.kind.as_str(), w.id.as_str(), w.part), ("work", "53785", Some(1)));
        assert_eq!(link("https://www.digitalconcerthall.com/de/film/388").unwrap().lang, "de");
        assert!(!matches("https://www.digitalconcerthall.com/en/live"));
        let s = json!({"channel": {"vod_mixed": {"stream": [{"url": "https://h/a.m3u8"}]}}});
        assert_eq!(stream_urls(&s), vec!["https://h/a.m3u8"]);
        assert_eq!(abs("//api.x/v2/streams/1"), "https://api.x/v2/streams/1");
    }
}
