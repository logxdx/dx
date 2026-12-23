//! Radio Kapitał (yt-dlp's RadioKapital, RadioKapitalShow): shows and their episodes, whose audio is on Mixcloud.
//! - an episode (`radiokapital.pl/shows/<show>/<episode>`): the station's WordPress API (`wp-json/kapital/v1`, now
//!   served from `api.radiokapital.pl`) or, when that does not answer, the same episode record in the page's Next.js
//!   state; its Mixcloud upload is extracted by dx's Mixcloud support, with the station's title, text and tags;
//! - a show (`radiokapital.pl/shows/<show>`): its episodes, page by page from the API, else the page's first page.

use super::common::{clean_html, get_status, page, re};
use crate::extract::sites::mixcloud;
use crate::extract::util::{html_unescape, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const SITE: &str = "Radio Kapitał";
const API: &str = "https://api.radiokapital.pl/wp-json/kapital/v1";

enum Page {
    Episode(String),
    Show(String),
}

fn page_kind(url: &str) -> Option<Page> {
    static SHOW: OnceLock<regex::Regex> = OnceLock::new();
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&SHOW, r"^https?://(?:www\.)?radiokapital\.pl/shows/([a-z\d-]+)/?(?:$|[?#])").captures(url) {
        return Some(Page::Show(c[1].to_string()));
    }
    let c = re(&EP, r"^https?://(?:www\.)?radiokapital\.pl/shows/[a-z\d-]+/([a-z\d-]+)").captures(url)?;
    Some(Page::Episode(c[1].to_string()))
}

pub fn matches(url: &str) -> bool {
    page_kind(url).is_some()
}

/// A JSON answer of the API, or None when it is down (it now answers 502, or the site's HTML).
async fn api(http: &Http, path: &str) -> Option<Value> {
    let (status, _, body) = get_status(http, &format!("{API}/{path}"), &[("Accept", "application/json")]).await.ok()?;
    if status != 200 {
        return None;
    }
    serde_json::from_str(&body).ok()
}

/// The Next.js state of a page.
fn next_state(html: &str) -> Option<Value> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r#"(?s)<script id="__NEXT_DATA__"[^>]*>(.*?)</script>"#).captures(html)?;
    let v: Value = serde_json::from_str(&c[1]).ok()?;
    Some(v["props"]["pageProps"]["initialState"].clone())
}

/// `dd/mm/yyyy` as `yyyymmdd`.
fn release_date(published: &str) -> Option<String> {
    let mut p = published.split('/');
    let (d, m, y) = (p.next()?, p.next()?, p.next()?);
    (d.len() == 2 && m.len() == 2 && y.len() == 4).then(|| format!("{y}{m}{d}"))
}

fn entry(ep: &Value) -> Option<Entry> {
    let link = jstr(ep, &["link"]).map(|l| format!("https://radiokapital.pl{l}")).or_else(|| jstr(ep, &["mixcloud_url"]))?;
    Some(Entry { url: link, id: jstr(ep, &["slug"]), title: jstr(ep, &["title"]).map(|t| html_unescape(&t)), duration: jnum(ep, &["duration"]).map(|m| m * 60.0), uploader: None })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page_kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Episode(slug) => {
            let ep = match api(http, &format!("episodes/{slug}")).await {
                Some(v) if v["mixcloud_url"].is_string() => v,
                _ => {
                    let (_, html) = page(http, url, SITE).await?;
                    next_state(&html).map(|s| s["episode"]["data"].clone()).ok_or_else(|| ExtractError::parse(format!("{SITE}: no episode data on the page")))?
                }
            };
            let mix = jstr(&ep, &["mixcloud_url"]).ok_or_else(|| ExtractError::unavailable(format!("{SITE}: this episode has no recording")))?;
            match mixcloud::extract(http, &mix).await? {
                Extracted::Video(mut m) => {
                    if let Some(t) = jstr(&ep, &["title"]) {
                        m.title = html_unescape(&t);
                    }
                    if let Some(c) = jstr(&ep, &["content"]).map(|c| clean_html(&c)).filter(|c| !c.is_empty()) {
                        m.description = Some(c);
                    }
                    let tags: Vec<String> = ep["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["name"])).collect();
                    if !tags.is_empty() {
                        m.tags = tags;
                    }
                    if m.upload_date.is_none() {
                        m.upload_date = jstr(&ep, &["published"]).and_then(|p| release_date(&p));
                    }
                    m.webpage_url = url.to_string();
                    Ok(Extracted::Video(m))
                }
                other => Ok(other),
            }
        }
        Page::Show(slug) => {
            let mut entries = Vec::new();
            let (id, title) = match api(http, &format!("shows/{slug}")).await {
                Some(show) => {
                    let sid = jstr(&show, &["id"]).unwrap_or_else(|| slug.clone());
                    for n in 1..200 {
                        let Some(list) = api(http, &format!("episodes?show={sid}&page={n}")).await else { break };
                        entries.extend(list["items"].as_array().into_iter().flatten().filter_map(entry));
                        if list["next"].is_null() {
                            break;
                        }
                    }
                    (sid, jstr(&show, &["title"]))
                }
                None => (slug.clone(), None),
            };
            let (id, title) = if entries.is_empty() {
                let (_, html) = page(http, url, SITE).await?;
                let state = next_state(&html).ok_or_else(|| ExtractError::parse(format!("{SITE}: no show data on the page")))?;
                entries.extend(state["episodes"]["items"].as_array().into_iter().flatten().filter_map(entry));
                (jstr(&state["show"], &["id"]).unwrap_or(id), jstr(&state["show"], &["title"]).or(title))
            } else {
                (id, title)
            };
            if entries.is_empty() {
                return Err(ExtractError::unavailable(format!("{SITE}: this show has no episodes")));
            }
            Ok(Extracted::Playlist(Playlist {
                title: title.map(|t| html_unescape(&t)).unwrap_or_else(|| slug.clone()),
                id,
                extractor: "radiokapital:show".into(),
                webpage_url: url.to_string(),
                uploader: Some("Radio Kapitał".into()),
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_state() {
        assert!(matches!(page_kind("https://radiokapital.pl/shows/tutaj-sa-smoki/5-its-okay-to-be-immaterial"), Some(Page::Episode(e)) if e == "5-its-okay-to-be-immaterial"));
        assert!(matches!(page_kind("https://radiokapital.pl/shows/wesz"), Some(Page::Show(s)) if s == "wesz"));
        assert!(matches!(page_kind("https://www.radiokapital.pl/shows/wesz/"), Some(Page::Show(_))));
        assert!(page_kind("https://radiokapital.pl/people/x").is_none());
        assert_eq!(release_date("20/05/2021").as_deref(), Some("20210520"));
        let html = r##"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"initialState":{"episode":{"data":{"slug":"5-x","title":"#5: It&#8217;s okay","link":"/shows/t/5-x","duration":"60","mixcloud_url":"https://www.mixcloud.com/radiokapital/x/"}}}}}}</script>"##;
        let s = next_state(html).unwrap();
        assert_eq!(s["episode"]["data"]["mixcloud_url"], "https://www.mixcloud.com/radiokapital/x/");
        let e = entry(&s["episode"]["data"]).unwrap();
        assert_eq!((e.url.as_str(), e.title.as_deref(), e.duration), ("https://radiokapital.pl/shows/t/5-x", Some("#5: It\u{2019}s okay"), Some(3600.0)));
    }
}
