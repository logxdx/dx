//! PyVideo.org talks (`pyvideo.org/<event>/<slug>.html`): the talk's record in the `pyvideo/data` repository lists
//! where the recording lives (YouTube, archive.org, a file); each becomes an entry. Without a record, the page's
//! "Media URL" links are used.

use super::common::search;
use crate::extract::util::{html_unescape, meta, path_parts};
use crate::extract::{Entry, ExtractError, Extracted, Http, Playlist, Result};
use serde_json::Value;

/// (event, talk slug).
fn talk(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "pyvideo.org" {
        return None;
    }
    let p = path_parts(url);
    let [cat, page, ..] = p.as_slice() else { return None };
    let slug: String = page.chars().take_while(|c| *c != '.' && *c != '&').collect();
    (!slug.is_empty()).then(|| (cat.clone(), slug))
}

pub fn matches(url: &str) -> bool {
    talk(url).is_some()
}

fn data_entries(v: &Value) -> Vec<Entry> {
    let title = v["title"].as_str().map(str::to_string);
    v["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["url"].as_str().filter(|u| u.starts_with("http")))
        .map(|u| Entry { url: u.to_string(), title: title.clone(), ..Default::default() })
        .collect()
}

fn page_entries(html: &str) -> Vec<Entry> {
    let Some(block) = search(html, &[r"(?s)Media URL:(.+?)</li>"]) else { return Vec::new() };
    let title = meta(html, &["og:title"]);
    let re = regex::Regex::new(r#"<a[^>]+href=["'](http[^"']+)["']"#).expect("valid regex");
    re.captures_iter(&block).map(|c| Entry { url: html_unescape(&c[1]), title: title.clone(), ..Default::default() }).collect()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (cat, slug) = talk(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let data = http.get_json(&format!("https://raw.githubusercontent.com/pyvideo/data/master/{cat}/videos/{slug}.json"), &[]).await.ok();
    let (title, entries) = match &data {
        Some(v) => (v["title"].as_str().map(str::to_string), data_entries(v)),
        None => {
            let (_, html) = http.get_text(url, &[]).await?;
            (meta(&html, &["og:title"]), page_entries(&html))
        }
    };
    if entries.is_empty() {
        return Err(ExtractError::unavailable("PyVideo: no recording listed for this talk"));
    }
    Ok(Extracted::Playlist(Playlist {
        id: slug.clone(),
        title: title.unwrap_or(slug),
        extractor: "Pyvideo".into(),
        webpage_url: url.to_string(),
        entries,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            talk("http://pyvideo.org/pycon-us-2013/become-a-logging-expert-in-30-minutes.html"),
            Some(("pycon-us-2013".into(), "become-a-logging-expert-in-30-minutes".into()))
        );
        assert!(!matches("https://pyvideo.org/events.html"));
    }

    #[test]
    fn entries() {
        let v: Value = serde_json::from_str(r#"{"title":"T","videos":[{"type":"mp4","url":"http://s3/a.mp4"},{"type":"youtube","url":"https://www.youtube.com/watch?v=24_4WWkSmNo"},{"type":"x"}]}"#).unwrap();
        let e = data_entries(&v);
        assert_eq!(e.len(), 2);
        assert_eq!(e[1].url, "https://www.youtube.com/watch?v=24_4WWkSmNo");
        let html = r#"<meta property="og:title" content="Talk"><li>Media URL: <a href="https://www.youtube.com/watch?v=x">y</a></li>"#;
        assert_eq!(page_entries(html)[0].title.as_deref(), Some("Talk"));
    }
}
