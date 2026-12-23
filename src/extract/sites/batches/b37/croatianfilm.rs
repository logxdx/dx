//! croatian.film (`www.croatian.film/<lang>/films/<id>[/watch]`): the site's API names the film's Vimeo video, which
//! is handed to the Vimeo extractor with the film page as Referer (the videos are embed-only). Films outside Croatia
//! answer GEO_BLOCKED, as the API says.

use super::common::{re, search};
use crate::extract::util::{jstr, smuggle_referer};
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn film_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https://?(?:www\.)?croatian\.film/[a-z]{2}/[^/?#]+/(\d+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    film_id(url).is_some()
}

/// The Vimeo player link of an API answer, or the error it reports.
fn vimeo_link(d: &Value, page: &str) -> Result<String> {
    let errors: Vec<&Value> = d["errors"].as_array().into_iter().flatten().filter(|e| e["code"].is_string()).collect();
    if !errors.is_empty() {
        if errors.iter().any(|e| e["code"] == "INVALID_COUNTRY") {
            return Err(ExtractError::new("GEO_BLOCKED", "croatian.film: this film is only available in Croatia"));
        }
        let details: Vec<String> = errors.iter().filter_map(|e| jstr(e, &["details"]).or_else(|| jstr(e, &["code"]))).collect();
        return Err(ExtractError::unavailable(format!("croatian.film: {}", details.join("; "))));
    }
    let vimeo = jstr(d, &["video", "vimeoURL"]).ok_or_else(|| ExtractError::unavailable("croatian.film: this film has no video"))?;
    let id = search(&vimeo, &[r"/videos/(\d+)"]).ok_or_else(|| ExtractError::parse("croatian.film: no Vimeo id in the API answer"))?;
    Ok(smuggle_referer(&format!("https://player.vimeo.com/video/{id}"), page))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = film_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, d) = http.get_json_status(&format!("https://api.croatian.film/api/videos/{id}"), &[]).await?;
    Ok(Extracted::Url { url: vimeo_link(&d, url)? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_api() {
        assert_eq!(film_id("https://www.croatian.film/hr/films/72472").as_deref(), Some("72472"));
        assert_eq!(film_id("https://www.croatian.film/en/films/75904/watch").as_deref(), Some("75904"));
        assert!(!matches("https://www.croatian.film/hr/films"));
        let d = json!({"video": {"vimeoURL": "https://vimeo.com/videos/1078340774"}});
        let l = vimeo_link(&d, "https://www.croatian.film/hr/films/72472").unwrap();
        assert!(l.starts_with("https://player.vimeo.com/video/1078340774#dx-referer="));
        let geo = json!({"errors": [{"code": "INVALID_COUNTRY", "details": "x"}]});
        assert_eq!(vimeo_link(&geo, "p").unwrap_err().code, "GEO_BLOCKED");
        let other = json!({"errors": [{"code": "NOT_FOUND", "details": "Video not found"}]});
        assert!(vimeo_link(&other, "p").unwrap_err().message.contains("Video not found"));
    }
}
