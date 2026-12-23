//! SunPorno: today's KVS pages (`sunporno.com/v/<id>/<slug>/`, files in the player's `flashvars`) and yt-dlp's
//! older shapes (`sunporno.com/videos/<id>/`, `embeds.sunporno.com/embed/<id>`, HTML5 `<source>` files). The old
//! numbering is gone: such links now land on the home page and answer VIDEO_UNAVAILABLE.

use super::common::{find_all, html5_formats, kvs_formats, search};
use crate::extract::util::{html_title, meta, path_parts, url_join, url_ext};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

#[derive(Debug, PartialEq)]
enum Kind {
    /// `/v/<id>/<slug>/`: fetched as is.
    Page(String),
    /// Older `/videos/<id>` and embed links.
    Old(String),
}

fn kind(url: &str) -> Option<Kind> {
    let u = url::Url::parse(url).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    let p = path_parts(url);
    let num = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    match (h.as_str(), p.as_slice()) {
        ("sunporno.com" | "www.sunporno.com", [v, id, _slug, ..]) if v == "v" && num(id) => Some(Kind::Page(id.clone())),
        ("sunporno.com" | "www.sunporno.com", [v, id, ..]) if v == "videos" && num(id) => Some(Kind::Old(id.clone())),
        ("embeds.sunporno.com", [e, id, ..]) if e == "embed" && num(id) => Some(Kind::Old(id.clone())),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Seconds from the page description's "Video duration: 39 minutes 03 seconds" or an `itemprop="duration"` clock.
fn duration_of(html: &str) -> Option<f64> {
    if let Some(c) = regex::Regex::new(r"Video duration:\s*(?:(\d+)\s*hours?\s*)?(?:(\d+)\s*minutes?\s*)?(?:(\d+)\s*seconds?)?").ok()?.captures(html) {
        let g = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
        let total = g(1) * 3600.0 + g(2) * 60.0 + g(3);
        if total > 0.0 {
            return Some(total);
        }
    }
    search(html, &[r#"itemprop="duration"[^>]*>\s*(\d+:\d+)\s*<"#, r">Duration:\s*<span[^>]+>\s*(\d+:\d+)\s*<"]).and_then(|d| crate::extract::util::parse_duration(&d))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let k = kind(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (id, fetch) = match &k {
        Kind::Page(id) => (id.clone(), url.to_string()),
        Kind::Old(id) => (id.clone(), format!("https://www.sunporno.com/videos/{id}/")),
    };
    let (page_url, html) = http.get_text(&fetch, &[]).await?;
    if url::Url::parse(&page_url).map(|u| u.path() == "/").unwrap_or(false) {
        return Err(ExtractError::unavailable(format!("SunPorno: video {id} is gone (the site sends its link to the home page)")));
    }
    let (mut formats, vars) = kvs_formats(&html, &page_url);
    if formats.is_empty() {
        formats = html5_formats(&page_url, &html).0;
    }
    if formats.is_empty() {
        for u in find_all(&html, r#"<(?:source|video) src="([^"]+)""#) {
            let u = url_join(&page_url, &u);
            let ext = url_ext(&u).unwrap_or_else(|| "mp4".into());
            formats.push(Format::http(&ext, &u, &ext));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable(format!("SunPorno: no video files for {id}")));
    }
    let title = meta(&html, &["og:title"])
        .or_else(|| html_title(&html).map(|t| t.trim_end_matches(" - SunPorno.com").to_string()))
        .unwrap_or_else(|| id.clone());
    Ok(Extracted::Video(Media {
        id: vars.get("video_id").cloned().unwrap_or(id),
        title,
        extractor: "SunPorno".into(),
        webpage_url: page_url,
        description: meta(&html, &["description"]),
        thumbnail: vars.get("preview_url").cloned().or_else(|| meta(&html, &["og:image"])),
        duration: duration_of(&html),
        view_count: search(&html, &[r#"class="views">(?:<noscript>)?\s*(\d+)\s*<"#]).and_then(|v| v.parse().ok()),
        age_limit: Some(18),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_duration() {
        assert_eq!(kind("http://www.sunporno.com/videos/807778/"), Some(Kind::Old("807778".into())));
        assert_eq!(kind("http://embeds.sunporno.com/embed/807778"), Some(Kind::Old("807778".into())));
        assert_eq!(kind("https://www.sunporno.com/v/15658/cute-short-haired-amateur-teen-porn-video/"), Some(Kind::Page("15658".into())));
        assert!(!matches("https://www.sunporno.com/"));
        assert!(!matches("https://www.sunporno.com/v/15658/"));
        assert_eq!(duration_of("<meta name=\"description\" content=\"x. Video duration: 39 minutes 03 seconds.\"/>"), Some(2343.0));
        assert_eq!(duration_of(r#"<span itemprop="duration" content="x">5:02</span>"#), Some(302.0));
    }
}
