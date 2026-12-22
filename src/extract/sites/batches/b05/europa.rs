//! European Parliament webstreams (`multimedia.europarl.europa.eu/<lang>/webstreaming/<slug>_<date>-<time>-<KIND>`):
//! the meeting's HLS from the Parliament's meeting API, titled from the page's Next.js data. The site sits behind an
//! AWS WAF browser challenge, which dx doesn't solve.

use crate::extract::util::{date_from_unix, host, jstr, json_after_re, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use regex::Regex;
use std::sync::OnceLock;

const API: &str = "https://acs-api.europarl.connectedviews.eu/api/FullMeeting";
const TENANT: &str = "bae646ca-1fc8-4363-80ba-2c04f06b4968";

pub fn matches(url: &str) -> bool {
    meeting_ref(url).is_some()
}

/// The meeting reference (`20220914-0900-PLENARY`): the part of the last path segment after the last `_`.
fn meeting_ref(url: &str) -> Option<String> {
    if host(url) != "multimedia.europarl.europa.eu" {
        return None;
    }
    let p = path_parts(url);
    let i = p.iter().position(|s| s == "webstreaming")?;
    if i > 1 || p.len() != i + 2 {
        return None;
    }
    let last = &p[i + 1];
    let r = last.rsplit('_').next()?;
    (!r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| r.to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let r = meeting_ref(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // The page (for its title and live flag) answers an empty 202 (`x-amzn-waf-action: challenge`) to clients that
    // haven't passed the WAF's JavaScript check; cookies from a browser session that did (`--cookies`) get through.
    let (_, html) = http.get_text(url, &[]).await?;
    if html.trim().is_empty() {
        return Err(ExtractError::blocked("multimedia.europarl.europa.eu"));
    }
    static NEXT: OnceLock<Regex> = OnceLock::new();
    let re = NEXT.get_or_init(|| Regex::new(r#"<script[^>]+id="__NEXT_DATA__"[^>]*>"#).unwrap());
    let props = json_after_re(&html, re).and_then(|n| n.pointer("/props/pageProps").cloned()).unwrap_or_default();
    let info = http.get_json(&format!("{API}?api-version=1.0&tenantId={TENANT}&externalReference={r}"), &[]).await?;
    let mut hls: Vec<String> = info["meetingVideo"]["hlsUrl"].as_str().map(str::to_string).into_iter().collect();
    for v in info["meetingVideos"].as_array().into_iter().flatten() {
        if let Some(u) = jstr(v, &["hlsUrl"]) {
            if !hls.contains(&u) {
                hls.push(u);
            }
        }
    }
    if hls.is_empty() {
        return Err(ExtractError::unavailable("European Parliament: no stream for this meeting (yet)"));
    }
    let formats = hls.iter().enumerate().map(|(i, u)| Format::hls(&if i == 0 { "hls".into() } else { format!("hls-{}", i + 1) }, u)).collect();
    let ts = jstr(&info, &["startDateTime"]).as_deref().and_then(unix_from_iso);
    let title = jstr(&props, &["mediaItem", "title"]).or_else(|| jstr(&props, &["title"])).unwrap_or_else(|| r.clone());
    Ok(Extracted::Video(Media {
        id: jstr(&info, &["id"]).unwrap_or_else(|| r.clone()),
        title,
        extractor: "europarl:webstream".into(),
        webpage_url: url.to_string(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        is_live: Some(jstr(&props, &["mediaItem", "mediaSubType"]).as_deref() == Some("Live")),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_refs() {
        assert_eq!(meeting_ref("https://multimedia.europarl.europa.eu/pl/webstreaming/plenary-session_20220914-0900-PLENARY").as_deref(), Some("20220914-0900-PLENARY"));
        assert_eq!(meeting_ref("https://multimedia.europarl.europa.eu/en/webstreaming/20240320-1345-SPECIAL-PRESSER").as_deref(), Some("20240320-1345-SPECIAL-PRESSER"));
        assert_eq!(
            meeting_ref("https://multimedia.europarl.europa.eu/webstreaming/briefing-for-media-on-2024-european-elections_20240429-1000-SPECIAL-OTHER").as_deref(),
            Some("20240429-1000-SPECIAL-OTHER")
        );
        assert!(meeting_ref("https://multimedia.europarl.europa.eu/en/home").is_none());
        assert!(meeting_ref("https://www.europarl.europa.eu/en/webstreaming/x_1").is_none());
    }
}
