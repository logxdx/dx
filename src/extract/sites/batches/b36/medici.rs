//! medici.tv classical music (`www.medici.tv/<lang>/<category>/<slug>`, `edu.medici.tv/...`): the Satie API names
//! the film's HLS stream. Full films are for subscribers: with a signed-in browser's `--cookies` (the
//! `auth._token.mAuth` cookie becomes the API's Authorization) the full film comes back; without it only the
//! preview, which dx then marks in the format note (as yt-dlp warns).

use super::common::re;
use crate::extract::util::{date_from_unix, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

fn parse_url(url: &str) -> Option<(String, bool)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:(www|edu)\.)?medici\.tv/[a-z]{2}/[\w.-]+/([^/?#&]+)").captures(url)?;
    Some((c[2].to_string(), c.get(1).map(|m| m.as_str()) == Some("edu")))
}

pub fn matches(url: &str) -> bool {
    parse_url(url).is_some()
}

/// The value of cookie `name` in a `Cookie:` header, percent-decoded.
fn cookie_value(header: &str, name: &str) -> Option<String> {
    let v = header.split(';').find_map(|p| p.trim().strip_prefix(name)?.strip_prefix('='))?;
    let v = url::form_urlencoded::parse(format!("v={}", v.replace('+', "%2B")).as_bytes()).next()?.1.into_owned();
    (!v.is_empty()).then_some(v)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (display_id, edu) = parse_url(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let origin = crate::extract::util::origin(url).unwrap_or_else(|| "https://www.medici.tv".into());
    let referer = format!("{origin}/");
    let auth = http.cookie_header(url).and_then(|h| cookie_value(&h, "auth._token.mAuth"));
    let mut hdr: Vec<(&str, &str)> =
        vec![("Device-Type", "web"), ("Origin", origin.as_str()), ("Referer", referer.as_str()), ("Accept", "application/json, text/plain, */*")];
    if let Some(a) = auth.as_deref() {
        hdr.push(("Authorization", a));
    }
    let sub = if edu { "edu-" } else { "" };
    let data = http.get_json(&format!("https://api.medici.tv/{sub}satie/edito/movie-file/{display_id}/"), &hdr).await?;
    let video = &data["video"];
    let m3u8 = jstr(video, &["video_url"]).ok_or_else(|| ExtractError::unavailable("medici.tv: no video for this page"))?;
    let preview = video["is_full_video"].as_bool() != Some(true) && video["is_limited_by_user_access"].as_bool() == Some(true);
    let mut f = Format::hls("hls", &m3u8);
    if preview {
        f.format_note = Some("preview only (the full film is for subscribers; pass --cookies)".into());
    }
    let ts = jstr(&data, &["date_publish"]).and_then(|d| unix_from_iso(&d));
    let id = jstr(&data, &["id"]).unwrap_or_else(|| display_id.clone());
    Ok(Extracted::Video(Media {
        title: jstr(&data, &["title"]).unwrap_or_else(|| display_id.clone()),
        id,
        extractor: "Medici".into(),
        webpage_url: url.to_string(),
        description: jstr(&data, &["subtitle"]),
        thumbnail: jstr(&data, &["picture"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: video["is_live_stream"].as_bool().filter(|l| *l),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_cookie() {
        assert_eq!(
            parse_url("https://www.medici.tv/en/operas/thomas-ades-the-exterminating-angel-calixto-bieito-opera-bastille-paris"),
            Some(("thomas-ades-the-exterminating-angel-calixto-bieito-opera-bastille-paris".into(), false))
        );
        assert_eq!(parse_url("https://edu.medici.tv/en/masterclasses/yvonne-loriod-olivier-messiaen"), Some(("yvonne-loriod-olivier-messiaen".into(), true)));
        assert!(!matches("https://www.medici.tv/en"));
        assert_eq!(cookie_value("a=1; auth._token.mAuth=Bearer%20abc; b=2", "auth._token.mAuth").as_deref(), Some("Bearer abc"));
        assert_eq!(cookie_value("a=1", "auth._token.mAuth"), None);
    }
}
