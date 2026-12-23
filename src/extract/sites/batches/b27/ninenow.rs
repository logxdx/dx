//! 9Now (`9now.com.au/<show>/<season>/clip-<id>` and `/episode-<n>`): the page's Next.js payload names the Brightcove
//! video, played through dx's Brightcove extractor; the page gives the title, description and season/episode.
//! 9Now's streams only play in Australia, and some episodes are DRM-protected.

use super::common::{cap, next_flight};
use crate::extract::sites::brightcove;
use crate::extract::util::{json_at, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Http, Result, Thumbnail};
use serde_json::Value;

const BRIGHTCOVE: &str = "http://players.brightcove.net/4460760524001/default_default/index.html?videoId=";

/// (display id, `clip` or `episode`).
fn parse(url: &str) -> Option<(String, String)> {
    let re = crate::extract::util::regex_cached(r"^https?://(?:www\.)?9now\.com\.au/(?:[^/?#]+/){2}((clip|episode)-[^/?#]+)").ok()?;
    let c = re.captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The first `"payload":{...}` object of the page's flight data.
fn payload(flight: &str) -> Option<Value> {
    let mut from = 0;
    while let Some(i) = flight[from..].find("\"payload\":") {
        let at = from + i + "\"payload\":".len();
        if flight[at..].trim_start().starts_with('{') {
            if let Some(v) = json_at(flight, at).filter(|v| v.is_object()) {
                return Some(v);
            }
        }
        from = at;
    }
    None
}

/// The Brightcove id of the payload's video: `brightcoveId`, else `ref:<referenceId>`.
fn brightcove_id(p: &Value, kind: &str) -> Option<String> {
    let v = &p[kind]["video"];
    jstr(v, &["brightcoveId"]).filter(|s| !s.is_empty()).or_else(|| jstr(v, &["referenceId"]).filter(|s| !s.is_empty()).map(|r| format!("ref:{r}")))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, kind) = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    let p = payload(&next_flight(&html)).ok_or_else(|| ExtractError::parse("9Now: no video data on this page"))?;
    if p[&kind]["video"]["drm"].as_bool() == Some(true) {
        return Err(ExtractError::drm("9Now"));
    }
    let bc = brightcove_id(&p, &kind).ok_or_else(|| ExtractError::unavailable("9Now: this page has no video"))?;
    let item = &p[&kind];
    let mut m = match brightcove::extract(http, &format!("{BRIGHTCOVE}{bc}")).await {
        Ok(Extracted::Video(m)) => m,
        Ok(other) => return Ok(other),
        // The playback API refuses requests from outside Australia.
        Err(e) if e.code == "HTTP_FORBIDDEN" || e.message.contains("CLIENT_GEO") => {
            return Err(ExtractError::new("GEO_BLOCKED", "9Now: this video is only available in Australia"))
        }
        Err(e) => return Err(e),
    };
    // The id stays the Brightcove video id, as yt-dlp reports it.
    if let Some(t) = jstr(item, &["name"]).filter(|t| !t.is_empty()) {
        m.title = t;
    }
    m.description = jstr(item, &["description"]).filter(|d| !d.is_empty()).or(m.description);
    if let Some(ts) = jstr(item, &["availability"]).and_then(|a| unix_from_iso(&a)) {
        m.timestamp = Some(ts);
        m.upload_date = Some(crate::extract::util::date_from_unix(ts));
    }
    if let Some(sizes) = item["image"]["sizes"].as_object() {
        let mut thumbs: Vec<Thumbnail> = sizes
            .iter()
            .filter_map(|(k, v)| {
                let u = v.as_str().filter(|u| u.starts_with("http"))?;
                Some(Thumbnail { url: u.to_string(), width: cap(r"^w(\d+)$", k, "").and_then(|w| w.parse().ok()), height: None })
            })
            .collect();
        thumbs.sort_by_key(|t| t.width.unwrap_or(0));
        if let Some(best) = thumbs.last() {
            m.thumbnail = Some(best.url.clone());
        }
        if !thumbs.is_empty() {
            m.thumbnails = thumbs;
        }
    }
    m.extractor = "9now.com.au".into();
    m.webpage_url = url.to_string();
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            parse("https://www.9now.com.au/today/season-2025/clip-cm8hw9h5z00080hquqa5hszq7"),
            Some(("clip-cm8hw9h5z00080hquqa5hszq7".into(), "clip".into()))
        );
        assert_eq!(parse("https://www.9now.com.au/afl-footy-show/2016/episode-19"), Some(("episode-19".into(), "episode".into())));
        assert!(matches("https://www.9now.com.au/lego-masters/season-3/episode-3"));
        assert!(!matches("https://www.9now.com.au/lego-masters"));
    }

    #[test]
    fn payload_data() {
        let flight = r#"x:{"payload":{"clip":{"name":"N","video":{"id":6370295582112,"brightcoveId":"6370295582112","drm":false}}}}"#;
        let p = payload(flight).unwrap();
        assert_eq!(brightcove_id(&p, "clip").as_deref(), Some("6370295582112"));
        let p2: Value = serde_json::json!({"episode": {"video": {"referenceId": "abc"}}});
        assert_eq!(brightcove_id(&p2, "episode").as_deref(), Some("ref:abc"));
    }
}
