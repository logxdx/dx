//! Cineteca Milano (`cinetecamilano.it/film/<id>`): the catalogue API (`/api/catalogo/<id>/`) gives the film's HLS
//! stream, read with the `cnt-token` sign-in cookie. The site has since been rebuilt: `/film/` pages answer 404 and the
//! API answers an HTML page, which (like yt-dlp) is read as a sign-in wall.

use super::common::cookie;
use crate::extract::util::{jnum, jstr, path_parts, unix_from_iso, url_join};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn film_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "cinetecamilano.it" {
        return None;
    }
    match path_parts(url).as_slice() {
        [f, id, ..] if f == "film" && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    film_id(url).is_some()
}

fn media(v: &Value, id: &str, url: &str) -> Result<Media> {
    if v["success"].as_bool() != Some(true) || !v["archive"].is_object() {
        return Err(ExtractError::unavailable("Cineteca Milano: video information not found"));
    }
    let a = &v["archive"];
    let hls = jstr(a, &["drm", "hls"]).ok_or_else(|| ExtractError::unavailable("Cineteca Milano: no stream for this film"))?;
    let ts = jstr(a, &["updated_at"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        id: id.to_string(),
        title: jstr(a, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: "CinetecaMilano".into(),
        webpage_url: url.to_string(),
        description: jstr(a, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        duration: jnum(a, &["duration"]).map(|m| m * 60.0),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        formats: vec![Format::hls("hls", &url_join(url, &hls))],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = film_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let auth = cookie(http, "https://www.cinetecamilano.it/", "cnt-token").map(|t| format!("Bearer {t}")).unwrap_or_default();
    let api = format!("https://www.cinetecamilano.it/api/catalogo/{id}/?");
    let v = match http.get_json(&api, &[("Referer", url), ("Authorization", &auth)]).await {
        Ok(v) => v,
        Err(e) if e.code == "EXTRACT_FAILED" || e.message.contains(" 500") => {
            return Err(ExtractError::login("Cineteca Milano: this film needs a signed-in account (use --cookies)"));
        }
        Err(e) if e.code == "NOT_FOUND" => {
            return Err(ExtractError::unavailable("Cineteca Milano: this film is not in the catalogue (the site's /film/ pages are gone)"));
        }
        Err(e) => return Err(e),
    };
    Ok(Extracted::Video(media(&v, &id, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(film_id("https://www.cinetecamilano.it/film/1942").as_deref(), Some("1942"));
        assert!(!matches("https://www.cinetecamilano.it/films"));
    }

    #[test]
    fn parse() {
        let v: Value = serde_json::from_str(r#"{"success":true,"archive":{"title":"Il draghetto","description":" d ","duration":52.3166,"updated_at":"2022-01-29 08:50:08","drm":{"hls":"/hls/x/master.m3u8"}}}"#).unwrap();
        let m = media(&v, "1942", "https://www.cinetecamilano.it/film/1942").unwrap();
        assert_eq!(m.formats[0].url, "https://www.cinetecamilano.it/hls/x/master.m3u8");
        assert_eq!(m.upload_date.as_deref(), Some("20220129"));
        assert_eq!(m.description.as_deref(), Some("d"));
        let bad: Value = serde_json::from_str(r#"{"success":false}"#).unwrap();
        assert!(media(&bad, "1", "u").is_err());
    }
}
