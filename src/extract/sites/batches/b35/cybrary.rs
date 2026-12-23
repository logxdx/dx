//! Cybrary (`app.cybrary.it/immersive/<enrollment>/activity/<activity>`, `app.cybrary.it/browse/course/<slug>`):
//! courses for signed-in members. The course API wants the member's session; a lesson's video is a Vimeo video
//! (played by dx's Vimeo extractor with Cybrary as the referer), a course lists its lessons.

use super::common::{get_json_status, re, search};
use crate::extract::util::jstr;
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;
use std::sync::OnceLock;

const API: &str = "https://app.cybrary.it/courses/api";

fn activity(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://app\.cybrary\.it/immersive/(\d+)/activity/(\d+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

fn course(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://app\.cybrary\.it/browse/course/([\w-]+)/?(?:$|[#?])").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    activity(url).is_some() || course(url).is_some()
}

/// A course API call with the member's session (`--cookies`); without one, or when refused, LOGIN_REQUIRED.
async fn call(http: &Http, path: String) -> Result<Value> {
    let url = format!("{API}/{path}");
    if !http.has_cookies_for(&url) {
        return Err(ExtractError::login("Cybrary: courses are for signed-in members (sign in and pass --cookies)"));
    }
    let (status, v) = get_json_status(http, &url, &[("Accept", "application/json")]).await?;
    match status {
        200..=299 if !v.is_null() => Ok(v),
        401 | 403 => Err(ExtractError::login("Cybrary: the session in --cookies was refused (sign in again)")),
        404 => Err(ExtractError::unavailable("Cybrary: no such course or activity")),
        s => Err(ExtractError::new("HTTP_STATUS", format!("Cybrary answered {s}"))),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    if let Some((enrollment, act)) = activity(url) {
        let c = call(http, format!("enrollment/{enrollment}")).await?;
        let content = &c["content"];
        let act_n: i64 = act.parse().unwrap_or(0);
        let a = content["learning_modules"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|m| m["activities"].as_array().cloned().unwrap_or_default())
            .find(|a| a["id"].as_i64() == Some(act_n))
            .ok_or_else(|| ExtractError::unavailable("Cybrary: no such activity in this course"))?;
        if !matches!(a["type"].as_str(), Some("Video Activity" | "Lesson Activity")) {
            return Err(ExtractError::unavailable("Cybrary: this activity is not a video"));
        }
        let launch = call(http, format!("catalog/{act}/launch")).await?;
        let vimeo = jstr(&launch, &["url"])
            .and_then(|u| search(&u, &[r"https?://player\.vimeo\.com/video/(\d+)"]))
            .or_else(|| launch["vendor_data"]["content"].as_array().into_iter().flatten().find_map(|x| jstr(x, &["videoId"])))
            .ok_or_else(|| ExtractError::unavailable("Cybrary: no video for this activity"))?;
        let link = crate::extract::util::smuggle_referer(&format!("https://player.vimeo.com/video/{vimeo}"), "https://api.cybrary.it");
        return Ok(Extracted::Url { url: link });
    }
    let slug = course(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let c = call(http, format!("catalog/browse/course/{slug}")).await?;
    let cid = jstr(&c, &["id"]).ok_or_else(|| ExtractError::parse("Cybrary: no course id"))?;
    let enrollment = call(http, format!("catalog/{cid}/enrollment")).await?;
    let eid = jstr(&enrollment, &["id"]).ok_or_else(|| ExtractError::login("Cybrary: not enrolled in this course"))?;
    let entries = c["content_item"]["learning_modules"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["activities"].as_array().cloned().unwrap_or_default())
        .filter_map(|a| {
            let id = jstr(&a, &["id"])?;
            Some(Entry { url: format!("https://app.cybrary.it/immersive/{eid}/activity/{id}"), title: jstr(&a, &["title"]), id: Some(id), ..Default::default() })
        })
        .collect();
    Ok(Extracted::Playlist(Playlist {
        id: jstr(&c, &["content_item", "id"]).unwrap_or(slug.clone()),
        title: jstr(&c, &["title"]).unwrap_or(slug),
        extractor: "CybraryCourse".into(),
        webpage_url: url.into(),
        uploader: None,
        entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(activity("https://app.cybrary.it/immersive/12487950/activity/63102"), Some(("12487950".into(), "63102".into())));
        assert_eq!(course("https://app.cybrary.it/browse/course/az-500-microsoft-azure-security-technologies").as_deref(), Some("az-500-microsoft-azure-security-technologies"));
        assert!(!matches("https://app.cybrary.it/browse/course/x/y"));
    }
}
