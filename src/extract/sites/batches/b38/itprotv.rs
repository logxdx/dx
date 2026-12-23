//! ITProTV (yt-dlp's ITProTV, ITProTVCourse; now ACI Learning): `app.itpro.tv/course/<course>/<episode>` and
//! `app.itpro.tv/course/<course>`. The signed-in app page carries a JWT (`{"passedToken":"..."}`) for the
//! consumer API, which lists a course's episodes and an episode's MP4 renditions (`jwVideo<height>Embed`) and
//! captions. Everything needs a subscriber's session (`--cookies`); without one the app sends the visitor to
//! the ACI Learning sign-in page, answered LOGIN_REQUIRED.

use super::common::{json, page, re};
use crate::extract::util::{enc, jnum, jstr};
use crate::extract::{Entry, ExtractError, Extracted, Format, Http, Media, Playlist, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const SITE: &str = "ITProTV";
const BRAND: &str = "00002560-0000-3fa9-0000-1d61000035f3";

enum Page {
    Episode(String, String),
    Course(String),
}

fn page_kind(url: &str) -> Option<Page> {
    static COURSE: OnceLock<regex::Regex> = OnceLock::new();
    static EP: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = re(&COURSE, r"^https?://app\.itpro\.tv/course/([\w-]+)/?(?:$|[#?])").captures(url) {
        return Some(Page::Course(c[1].to_string()));
    }
    let c = re(&EP, r"^https?://app\.itpro\.tv/course/([\w-]+)/([\w-]+)").captures(url)?;
    Some(Page::Episode(c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    page_kind(url).is_some()
}

fn jwt(html: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    Some(re(&RE, r#"\{"passedToken":"([\w-]+\.[\w-]+\.[\w-]+)","#).captures(html)?[1].to_string())
}

/// The app page and its API token; the sign-in page (or `{member: null}`) is LOGIN_REQUIRED.
async fn session(http: &Http, url: &str) -> Result<String> {
    let (final_url, html) = page(http, url, SITE).await?;
    static ANON: OnceLock<regex::Regex> = OnceLock::new();
    if final_url.contains("/login") || re(&ANON, r"^\{\s*member\s*:\s*null").is_match(&html) {
        return Err(ExtractError::login(format!("{SITE}: courses need a subscriber's session; pass --cookies from a signed-in browser")));
    }
    jwt(&html).ok_or_else(|| ExtractError::login(format!("{SITE}: no API token on the page (sign in and pass --cookies)")))
}

async fn call(http: &Http, kind: &str, id: &str, token: &str) -> Result<Value> {
    let path = match kind {
        "course" => format!("course?url={}&brand={BRAND}", enc(id)),
        _ => format!("brand/{BRAND}/episode?url={}", enc(id)),
    };
    let v = json(http, &format!("https://api.itpro.tv/api/urza/v3/consumer-web/{path}"), SITE, &[("Authorization", &format!("Bearer {token}"))]).await?;
    Ok(v[kind].clone())
}

fn episode_formats(ep: &Value) -> Vec<Format> {
    [320u32, 480, 720, 1080]
        .iter()
        .filter_map(|h| {
            let u = jstr(ep, &[&format!("jwVideo{h}Embed")]).filter(|u| u.starts_with("http"))?;
            let mut f = Format::http(&format!("{h}p"), &u, "mp4");
            f.height = Some(*h);
            Some(f)
        })
        .collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match page_kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Page::Episode(course_id, ep_id) => {
            let token = session(http, url).await?;
            let course = call(http, "course", &course_id, &token).await?;
            let ep = call(http, "episode", &ep_id, &token).await?;
            let formats = episode_formats(&ep);
            if formats.is_empty() {
                return Err(ExtractError::unavailable(format!("{SITE}: no video for this episode")));
            }
            let mut subtitles = BTreeMap::new();
            if let Some(vtt) = jstr(&ep, &["enCaptionData"]) {
                subtitles.insert("en".to_string(), vec![Subtitle { url: format!("data:text/vtt,{}", enc(&vtt)), ext: "vtt".into(), name: None }]);
            }
            Ok(Extracted::Video(Media {
                title: jstr(&ep, &["title"]).unwrap_or_else(|| ep_id.clone()),
                id: ep_id,
                extractor: "ITProTV".into(),
                webpage_url: url.to_string(),
                description: jstr(&ep, &["description"]),
                thumbnail: jstr(&ep, &["thumbnail"]),
                duration: jnum(&ep, &["length"]),
                channel: jstr(&course, &["name"]),
                channel_id: jstr(&course, &["url"]),
                formats,
                subtitles,
                ..Default::default()
            }))
        }
        Page::Course(course_id) => {
            let token = session(http, url).await?;
            let course = call(http, "course", &course_id, &token).await?;
            let entries = course["episodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    let slug = jstr(e, &["url"])?;
                    Some(Entry { url: format!("https://app.itpro.tv/course/{course_id}/{slug}"), id: Some(slug), title: jstr(e, &["title"]), duration: jnum(e, &["length"]), uploader: None })
                })
                .collect();
            Ok(Extracted::Playlist(Playlist {
                title: jstr(&course, &["name"]).unwrap_or_else(|| course_id.clone()),
                id: course_id,
                extractor: "ITProTVCourse".into(),
                webpage_url: url.to_string(),
                uploader: None,
                entries,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_parsing() {
        assert!(matches!(page_kind("https://app.itpro.tv/course/guided-tour"), Some(Page::Course(c)) if c == "guided-tour"));
        assert!(matches!(page_kind("https://app.itpro.tv/course/beyond-tech/"), Some(Page::Course(_))));
        assert!(matches!(
            page_kind("https://app.itpro.tv/course/guided-tour/introductionitprotv"),
            Some(Page::Episode(c, e)) if c == "guided-tour" && e == "introductionitprotv"
        ));
        assert!(page_kind("https://app.itpro.tv/dashboard").is_none());
        assert_eq!(jwt(r#"x{"passedToken":"aaa.bb-b.c_c","other":1}"#).as_deref(), Some("aaa.bb-b.c_c"));
        let ep = serde_json::json!({"jwVideo320Embed":"https://c/320.mp4","jwVideo1080Embed":"https://c/1080.mp4","jwVideo720Embed":""});
        let f = episode_formats(&ep);
        assert_eq!(f.iter().map(|f| f.height).collect::<Vec<_>>(), [Some(320), Some(1080)]);
    }
}
