//! O'Reilly learning (formerly Safari Books Online: safaribooksonline.com, oreilly.com, learning.oreilly.com).
//!
//! - Safari: a video part (`.../videos/<course>/<isbn>/<reference id>`, or a book-style
//!   `.../library/view/<course>/<isbn>/<part>.html` page naming it). The Kaltura reference id is looked up on
//!   O'Reilly's Kaltura partner (yt-dlp's widget `_1926081`) and handed to dx's Kaltura extractor.
//! - SafariApi: `.../api/v1/book/<isbn>/chapter[-content]/<part>.html`, the chapter record's web link.
//! - SafariCourse: a course (`.../library/view/<course>/<isbn>/`, `.../videos/<course>/<isbn>`,
//!   `.../api/v1/book/<isbn>/`, `techbus.safaribooksonline.com/<isbn>`): its chapters as a playlist.
//!
//! Courses, chapters and most videos need an O'Reilly subscription: pass `--cookies` from a signed-in browser,
//! otherwise LOGIN_REQUIRED.

use super::common::search;
use crate::extract::sites::kaltura;
use crate::extract::util::path_parts;
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::{json, Value};

const API_BASE: &str = "https://learning.oreilly.com/api/v1";
const PARTNER_ID: &str = "1926081";

#[derive(Debug, PartialEq)]
enum Kind {
    /// A video with its Kaltura reference id.
    Reference(String),
    /// A `library/view/<course>/<isbn>/<part>.html` page.
    Part,
    /// `api/v1/book/<isbn>/chapter/<part>.html`.
    Api,
    /// A course by its id.
    Course(String),
}

fn site_host(h: &str) -> bool {
    matches!(
        h,
        "safaribooksonline.com" | "www.safaribooksonline.com" | "oreilly.com" | "www.oreilly.com" | "learning.oreilly.com" | "www.learning.oreilly.com"
    )
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let h = u.host_str()?.to_ascii_lowercase();
    let p = path_parts(url);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    if h == "techbus.safaribooksonline.com" {
        return p.first().map(|id| Kind::Course(id.to_string()));
    }
    if !site_host(&h) {
        return None;
    }
    match p.as_slice() {
        ["library", "view", _, _, part, ..] if part.ends_with(".html") && part.len() > 5 => Some(Kind::Part),
        ["videos", _, _, refid, ..] if refid.split_once('-').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty()) => Some(Kind::Reference(refid.to_string())),
        ["api", "v1", "book", _, ch, part, ..] if (*ch == "chapter" || *ch == "chapter-content") && part.ends_with(".html") => Some(Kind::Api),
        ["library", "view", _, id, ..] | ["videos", _, id, ..] | ["api", "v1", "book", id, ..] => Some(Kind::Course(id.to_string())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// The Kaltura entry id behind O'Reilly reference id `refid`, from the partner's anonymous widget session.
async fn entry_for_reference(http: &Http, partner: &str, refid: &str) -> Result<String> {
    let ks = "{1:result:ks}";
    let req = json!({
        "apiVersion": "3.3.0", "clientTag": "html5:v3.1.0", "format": 1, "ks": "", "partnerId": partner,
        "1": {"expiry": 86400, "service": "session", "action": "startWidgetSession", "widgetId": format!("_{partner}")},
        "2": {"action": "list", "filter": {"referenceIdEqual": refid}, "service": "baseentry", "ks": ks,
              "responseProfile": {"type": 1, "fields": "id,name,referenceId"}},
    });
    let d = http.post_json("https://cdnapisec.kaltura.com/api_v3/service/multirequest", &req, &[]).await?;
    entry_of(&d).ok_or_else(|| ExtractError::unavailable(format!("O'Reilly: no video for reference {refid}")))
}

fn entry_of(d: &Value) -> Option<String> {
    d.as_array()?.get(1)?.pointer("/objects/0/id")?.as_str().map(str::to_string)
}

/// The SafariIE link for an API chapter record (`web_url`, turned into a `videos/` link when it is a book page).
fn chapter_link(part: &Value) -> Option<String> {
    let web = part["web_url"].as_str()?;
    if !web.contains("library/view") {
        return Some(web.to_string());
    }
    let web = web.replace("library/view", "videos");
    let keys = part["natural_key"].as_array()?;
    let (a, b) = (keys.first()?.as_str()?, keys.get(1)?.as_str()?);
    let base = web.rsplit_once('/')?.0;
    Some(format!("{base}/{a}-{}", b.strip_suffix(".html").unwrap_or(b)))
}

fn login_needed() -> ExtractError {
    ExtractError::login("O'Reilly: this needs a subscription (pass --cookies from a signed-in learning.oreilly.com session)")
}

async fn api_json(http: &Http, url: &str) -> Result<Value> {
    let (status, v) = http.get_json_status(url, &[("Accept", "application/json")]).await?;
    match status {
        200..=299 => Ok(v),
        401 | 403 => Err(login_needed()),
        404 if !http.has_cookies_for(url) => Err(login_needed()),
        _ => Err(ExtractError::new(if status == 404 { "NOT_FOUND" } else { "HTTP_STATUS" }, format!("O'Reilly API answered {status}"))),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Reference(refid) => {
            let entry = entry_for_reference(http, PARTNER_ID, &refid).await?;
            Ok(Extracted::Url { url: kaltura::canonical(PARTNER_ID, &entry) })
        }
        Kind::Part => {
            let (final_url, html) = match http.get_text(url, &[]).await {
                Ok(x) => x,
                Err(e) if matches!(e.code, "HTTP_FORBIDDEN" | "NOT_FOUND") && !http.has_cookies_for(url) => return Err(login_needed()),
                Err(e) => return Err(e),
            };
            if let Some(Kind::Reference(refid)) = kind(&final_url) {
                let entry = entry_for_reference(http, PARTNER_ID, &refid).await?;
                return Ok(Extracted::Url { url: kaltura::canonical(PARTNER_ID, &entry) });
            }
            if final_url.contains("/login") || final_url.contains("/member/") {
                return Err(login_needed());
            }
            let refid = search(&html, &[r#"data-reference-id=["']([^"']+)["']"#]).ok_or_else(login_needed)?;
            let partner = search(&html, &[r#"data-partner-id=["']([^"']+)["']"#]).unwrap_or_else(|| PARTNER_ID.into());
            let entry = entry_for_reference(http, &partner, &refid).await?;
            Ok(Extracted::Url { url: kaltura::canonical(&partner, &entry) })
        }
        Kind::Api => {
            let part = api_json(http, url).await?;
            let link = chapter_link(&part).ok_or_else(|| ExtractError::parse("O'Reilly: chapter record without a web link"))?;
            Ok(Extracted::Url { url: link })
        }
        Kind::Course(id) => {
            let course = api_json(http, &format!("{API_BASE}/book/{id}/?override_format=json")).await?;
            let chapters = course["chapters"].as_array().ok_or_else(|| ExtractError::unavailable(format!("O'Reilly: no chapters found for course {id}")))?;
            let entries = chapters.iter().filter_map(Value::as_str).map(|u| Entry { url: u.to_string(), ..Default::default() }).collect();
            Ok(Extracted::Playlist(Playlist {
                title: course["title"].as_str().map(str::to_string).unwrap_or_else(|| id.clone()),
                id,
                extractor: "safari:course".into(),
                webpage_url: url.to_string(),
                entries,
                ..Default::default()
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(kind("https://www.safaribooksonline.com/library/view/hadoop-fundamentals-livelessons/9780133392838/part00.html"), Some(Kind::Part));
        assert_eq!(kind("https://www.safaribooksonline.com/library/view/create-a-nodejs/100000006A0210/part00.html"), Some(Kind::Part));
        assert_eq!(
            kind("https://www.safaribooksonline.com/videos/python-programming-language/9780134217314/9780134217314-PYMC_13_00"),
            Some(Kind::Reference("9780134217314-PYMC_13_00".into()))
        );
        assert_eq!(
            kind("https://learning.oreilly.com/videos/hadoop-fundamentals-livelessons/9780133392838/9780133392838-00_SeriesIntro"),
            Some(Kind::Reference("9780133392838-00_SeriesIntro".into()))
        );
        assert_eq!(kind("https://www.oreilly.com/library/view/hadoop-fundamentals-livelessons/9780133392838/00_SeriesIntro.html"), Some(Kind::Part));
        assert_eq!(kind("https://www.safaribooksonline.com/api/v1/book/9780133392838/chapter/part00.html"), Some(Kind::Api));
        assert_eq!(kind("https://www.safaribooksonline.com/library/view/hadoop-fundamentals-livelessons/9780133392838/"), Some(Kind::Course("9780133392838".into())));
        assert_eq!(kind("https://www.safaribooksonline.com/api/v1/book/9781449396459/?override_format=json"), Some(Kind::Course("9781449396459".into())));
        assert_eq!(kind("http://techbus.safaribooksonline.com/9780134426365"), Some(Kind::Course("9780134426365".into())));
        assert_eq!(kind("https://learning.oreilly.com/videos/hadoop-fundamentals-livelessons/9780133392838"), Some(Kind::Course("9780133392838".into())));
        assert!(!matches("https://www.oreilly.com/"));
        assert!(!matches("https://www.oreilly.com/member/login/"));
    }

    #[test]
    fn records() {
        let part = json!({"web_url": "https://learning.oreilly.com/library/view/hadoop/9780133392838/part00.html", "natural_key": ["9780133392838", "part00.html"]});
        assert_eq!(chapter_link(&part).as_deref(), Some("https://learning.oreilly.com/videos/hadoop/9780133392838/9780133392838-part00"));
        let d = json!([{"ks": "x"}, {"totalCount": 1, "objects": [{"id": "0_qbqx90ic"}]}]);
        assert_eq!(entry_of(&d).as_deref(), Some("0_qbqx90ic"));
    }
}
