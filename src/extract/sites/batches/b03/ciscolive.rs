//! Cisco Live On-Demand Library (`ciscolive.com/...#/session/<id>` and search pages with `search.*` filters): the
//! session's Brightcove video (extracted by dx's Brightcove module) with the session's own title, abstract and
//! length, through the RainFocus API the library page uses. Sessions whose video is shown only to signed-in visitors
//! answer LOGIN_REQUIRED.

use super::common::clean_html;
use crate::extract::sites::brightcove;
use crate::extract::util::{jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use regex::Regex;
use serde_json::Value;

const API: &str = "https://events.rainfocus.com/api/";
/// The library page's widget credentials (catalog.js); the older pair yt-dlp ships is answered "Invalid API Profile".
const PROFILE_ID: &str = "HEedDIRblcZk7Ld3KHm1T0VUtZog9eG9";
const WIDGET_ID: &str = "M7n14I8sz0pklW1vybwVRdKrgdREj8sR";
const BRIGHTCOVE: &str = "https://players.brightcove.net/5647924234001/SyK2FdqjM_default/index.html?videoId=";

#[derive(Debug, PartialEq)]
enum Kind {
    Session(String),
    Search,
}

fn kind(url: &str) -> Option<Kind> {
    static RES: std::sync::OnceLock<(Regex, Regex)> = std::sync::OnceLock::new();
    let (session, search) = RES.get_or_init(|| {
        (
            Regex::new(r"^https?://(?:www\.)?ciscolive(?:\.cisco)?\.com/[^#]*#/session/([^/?&]+)").unwrap(),
            Regex::new(r"^https?://(?:www\.)?ciscolive(?:\.cisco)?\.com/(?:global/|on-demand/)?on-demand-library(?:\.html|/)").unwrap(),
        )
    });
    if let Some(c) = session.captures(url) {
        return Some(Kind::Session(c[1].to_string()));
    }
    search.is_match(url).then_some(Kind::Search)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn call(http: &Http, ep: &str, form: &[(&str, &str)], referer: &str) -> Result<Value> {
    let text = http
        .post_form(
            &format!("{API}{ep}"),
            form,
            &[("Origin", "https://www.ciscolive.com"), ("Referer", referer), ("rfApiProfileId", PROFILE_ID), ("rfWidgetId", WIDGET_ID)],
        )
        .await?;
    let v: Value = serde_json::from_str(&text).map_err(|e| ExtractError::parse(format!("Cisco Live: not JSON ({e})")))?;
    if jstr(&v, &["responseCode"]).is_some_and(|c| c != "0") {
        let msg = jstr(&v, &["responseMessage"]).unwrap_or_default();
        return Err(if msg.contains("No session") {
            ExtractError::unavailable(format!("Cisco Live: {msg} (the session was removed from the library)"))
        } else {
            ExtractError::parse(format!("Cisco Live API: {msg}"))
        });
    }
    Ok(v)
}

fn bc_id(item: &Value) -> Option<String> {
    jstr(item, &["videos", "0", "url"]).filter(|u| u.chars().all(|c| c.is_ascii_digit()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Session(id) => {
            let v = call(http, "session", &[("id", &id)], url).await?;
            let item = &v["items"][0];
            if item.is_null() {
                return Err(ExtractError::unavailable(format!("Cisco Live: session {id} not found")));
            }
            session(http, item).await
        }
        Kind::Search => search(http, url).await,
    }
}

async fn session(http: &Http, item: &Value) -> Result<Extracted> {
    let Some(bc) = bc_id(item) else {
        return Err(ExtractError::login("Cisco Live: this session's video is shown only to signed-in visitors; pass --cookies"));
    };
    let mut x = brightcove::extract(http, &format!("{BRIGHTCOVE}{bc}")).await?;
    if let Extracted::Video(m) = &mut x {
        if let Some(t) = jstr(item, &["title"]) {
            m.title = t;
        }
        if let Some(a) = jstr(item, &["abstract"]).map(|a| clean_html(&a)).filter(|a| !a.is_empty()) {
            m.description = Some(a);
        }
        if let Some(d) = jnum(item, &["times", "0", "length"]).or_else(|| jnum(item, &["length"])) {
            m.duration = Some(d * 60.0);
        }
        if let Some(p) = jstr(item, &["participants", "0", "fullName"]) {
            m.uploader = Some(p);
        }
        m.playlist = jstr(item, &["eventName"]);
        m.extractor = "CiscoLiveSession".into();
    }
    Ok(x)
}

async fn search(http: &Http, url: &str) -> Result<Extracted> {
    let mut query: Vec<(String, String)> = url::Url::parse(url)
        .map(|u| u.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect())
        .unwrap_or_default();
    query.retain(|(k, _)| k != "size" && k != "from" && k != "type");
    query.push(("type".into(), "session".into()));
    let mut size = 50usize;
    let mut from = 0usize;
    let mut entries = Vec::new();
    for _ in 0..100 {
        let mut q = query.clone();
        q.push(("size".into(), size.to_string()));
        q.push(("from".into(), from.to_string()));
        let form: Vec<(&str, &str)> = q.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let v = call(http, "search", &form, url).await?;
        let r = if v["sectionList"][0].is_object() { &v["sectionList"][0] } else { &v };
        let items = r["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for it in &items {
            if bc_id(it).is_none() {
                continue;
            }
            let Some(sid) = jstr(it, &["sessionID"]).or_else(|| jstr(it, &["externalID"])) else { continue };
            entries.push(Entry {
                url: format!("https://www.ciscolive.com/on-demand/on-demand-library.html#/session/{sid}"),
                id: Some(sid),
                title: jstr(it, &["title"]),
                duration: jnum(it, &["times", "0", "length"]).map(|m| m * 60.0),
                uploader: jstr(it, &["participants", "0", "fullName"]),
            });
        }
        if let Some(s) = r["size"].as_u64() {
            size = s as usize;
        }
        let total = r["total"].as_u64().map(|t| t as usize);
        if total.is_some_and(|t| from + size >= t) {
            break;
        }
        from += size;
    }
    if entries.is_empty() {
        return Err(ExtractError::login("Cisco Live: no session in this search has a public video (videos are shown to signed-in visitors); pass --cookies"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: "search".into(),
        title: "Search query".into(),
        extractor: "CiscoLiveSearch".into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("https://ciscolive.cisco.com/on-demand-library/?#/session/1423353499155001FoSs"), Some(Kind::Session("1423353499155001FoSs".into())));
        assert_eq!(
            kind("https://www.ciscolive.com/global/on-demand-library.html?search.event=ciscoliveemea2019#/session/15361595531500013WOU"),
            Some(Kind::Session("15361595531500013WOU".into()))
        );
        assert_eq!(kind("https://www.ciscolive.com/global/on-demand-library.html?#/session/1490051371645001kNaS"), Some(Kind::Session("1490051371645001kNaS".into())));
        assert_eq!(kind("https://ciscolive.cisco.com/on-demand-library/?search.event=ciscoliveus2018&search.technicallevel=scpsSkillLevel_aintroductory#/"), Some(Kind::Search));
        assert_eq!(kind("https://www.ciscolive.com/global/on-demand-library.html?search.technicallevel=scpsSkillLevel_aintroductory#/"), Some(Kind::Search));
        assert_eq!(kind("https://www.ciscolive.com/on-demand/on-demand-library.html"), Some(Kind::Search));
        assert_eq!(kind("https://www.ciscolive.com/"), None);
    }
}
