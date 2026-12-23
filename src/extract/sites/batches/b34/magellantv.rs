//! MagellanTV (`magellantv.com/watch/<slug>`, `/video/<slug>`): the page's Next.js data gives the video (or a series'
//! current episode) with its HLS manifests and metadata. Episodes behind the subscription carry no manifest; the
//! site's own error ("not available in your country", ...) is reported.

use super::common::{media, next_data, search};
use crate::extract::util::{jstr, parse_duration};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::Value;

fn slug(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?magellantv\.com/(?:watch|video)/([\w-]+)"])
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The HLS links of a video: every `manifests.*.hls` and `jwp_video_url`, without repeats.
fn manifests(d: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |u: Option<String>| {
        if let Some(u) = u.filter(|u| u.starts_with("http")) {
            if !out.contains(&u) {
                out.push(u);
            }
        }
    };
    for (_, m) in d["manifests"].as_object().into_iter().flatten() {
        add(jstr(m, &["hls"]));
    }
    add(jstr(d, &["jwp_video_url"]));
    out
}

/// `51MIN`, `1HR 5MIN`, `1:02:03` as seconds.
fn text_duration(s: &str) -> Option<f64> {
    let c = super::common::rx(r"(?i)^\s*(?:(\d+)\s*(?:h|hr|hrs|hours?))?\s*(?:(\d+)\s*(?:m|min|mins|minutes?))?\s*(?:(\d+)\s*(?:s|sec|secs|seconds?))?\s*$").captures(s);
    match c {
        Some(c) if c.get(1).or(c.get(2)).or(c.get(3)).is_some() => {
            let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
            Some(n(1) * 3600.0 + n(2) * 60.0 + n(3))
        }
        _ => parse_duration(s),
    }
}

/// `TV-14` -> 14, `TV-MA` -> 17, `TV-G` -> 0 (yt-dlp's `parse_age_limit` for US TV ratings).
fn age_limit(r: &str) -> Option<u32> {
    match r.trim().to_ascii_uppercase().as_str() {
        "TV-Y" | "TV-Y7" | "TV-G" | "G" => Some(0),
        "TV-PG" | "PG" => Some(10),
        "TV-14" | "PG-13" => Some(14),
        "TV-MA" | "R" => Some(17),
        "NC-17" => Some(18),
        s => s.trim_end_matches('+').parse().ok(),
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await?;
    let nd = next_data(&page).ok_or_else(|| ExtractError::parse("MagellanTV: no page data"))?;
    let ctx = &nd["props"]["pageProps"]["reactContext"];
    let data = [&ctx["video"]["detail"], &ctx["series"]["currentEpisode"]].into_iter().find(|v| v.is_object()).cloned().unwrap_or_default();
    let links = manifests(&data);
    if links.is_empty() {
        if let Some(err) = jstr(ctx, &["errorDetailPage", "errorMessage"]) {
            if err.contains("available in your country") {
                return Err(ExtractError::new("GEO_BLOCKED", format!("MagellanTV said: {err}")));
            }
            return Err(ExtractError::unavailable(format!("MagellanTV said: {err}")));
        }
        return Err(ExtractError::login("MagellanTV: no stream for this video (it may need a subscription; use --cookies)"));
    }
    let title = jstr(&data, &["title"]).unwrap_or_else(|| id.clone());
    let mut m = media("MagellanTV", &id, &title, url);
    m.formats = links.iter().enumerate().map(|(i, u)| Format::hls(&format!("hls-{i}"), u)).collect();
    m.description = jstr(&data, &["metadata", "description"]);
    m.duration = jstr(&data, &["duration"]).and_then(|d| text_duration(&d));
    m.age_limit = jstr(&data, &["ratingCategory"]).and_then(|r| age_limit(&r));
    m.tags = data["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_and_data() {
        assert_eq!(slug("https://www.magellantv.com/watch/incas-the-new-story?type=v").as_deref(), Some("incas-the-new-story"));
        assert_eq!(slug("https://www.magellantv.com/video/tortured-to-death-murdering-the-nanny").as_deref(), Some("tortured-to-death-murdering-the-nanny"));
        assert!(slug("https://www.magellantv.com/explore").is_none());
        let d = json!({"manifests": {"v1": {"hls": "https://a/s.m3u8"}, "v2": {"hls": "https://b/s.m3u8"}}, "jwp_video_url": "https://a/s.m3u8"});
        assert_eq!(manifests(&d).len(), 2);
        assert_eq!(age_limit("TV-14"), Some(14));
        assert_eq!(text_duration("51MIN"), Some(3060.0));
        assert_eq!(text_duration("1HR 4MIN"), Some(3840.0));
        assert_eq!(text_duration("1:00"), Some(60.0));
    }
}
