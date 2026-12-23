//! HIDIVE (`hidive.com/stream/<title>/<key>`, e.g. `s01e001`): the old player's settings call (`/play/settings`)
//! lists renditions (`<audio>_<version>_<extra>`) with HLS links and caption files. It needs a signed-in subscriber
//! (`--cookies`); a region refusal answers GEO_BLOCKED. HIDIVE has since moved to a new web player whose settings call
//! answers the site's page instead of JSON: that answers EXTRACTOR_FAILED with the reason.

use super::common::re;
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const PLAYER_ID: &str = "f4f895ce1ca713ba263b91caeb1daa2d08904783";

/// (title slug, key).
fn parts(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?hidive\.com/stream/([^/]+)/([^/?#&]+)").captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    parts(url).is_some()
}

/// Formats and subtitles from the settings answer.
fn renditions(settings: &Value) -> (Vec<Format>, BTreeMap<String, Vec<Subtitle>>) {
    let mut formats = Vec::new();
    let mut subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
    let mut seen: Vec<String> = Vec::new();
    for (rid, r) in settings["renditions"].as_object().into_iter().flatten() {
        let mut p = rid.split('_');
        let (audio, version, extra) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
        if let Some(u) = jstr(r, &["bitrates", "hls"]).filter(|u| u.starts_with("http")) {
            if !seen.contains(&u) {
                seen.push(u.clone());
                let mut f = Format::hls(rid, &u);
                f.language = Some(audio.to_string()).filter(|a| !a.is_empty());
                f.format_note = Some(format!("{version}, {extra}"));
                formats.push(f);
            }
        }
    }
    for (_, r) in settings["renditions"].as_object().into_iter().flatten() {
        for cc in r["ccFiles"].as_array().into_iter().flatten() {
            let Some(u) = cc[2].as_str().filter(|u| u.starts_with("http")).map(str::to_string) else { continue };
            let lang = cc[1].as_str().map(|l| l.replace(' ', "-").to_lowercase()).or_else(|| cc[0].as_str().map(str::to_string));
            let Some(lang) = lang else { continue };
            if seen.contains(&u) {
                continue;
            }
            seen.push(u.clone());
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "vtt".into());
            subs.entry(lang).or_default().push(Subtitle { url: u, ext, name: None });
        }
    }
    (formats, subs)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (title, key) = parts(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = http
        .post_form("https://www.hidive.com/play/settings", &[("Title", title.as_str()), ("Key", key.as_str()), ("PlayerId", PLAYER_ID)], &[("Referer", url)])
        .await?;
    let settings: Value = serde_json::from_str(&body).map_err(|_| {
        ExtractError::new("EXTRACTOR_FAILED", "HIDIVE: the old player's settings call no longer answers (HIDIVE moved to a new web player that dx doesn't handle)")
    })?;
    match jstr(&settings, &["restrictionReason"]).as_deref() {
        Some("RegionRestricted") => return Err(ExtractError::new("GEO_BLOCKED", "HIDIVE: this title is not available in your region (try --proxy)")),
        Some(r) if r != "None" => return Err(ExtractError::login(format!("HIDIVE said: {r} (a subscription may be needed; pass --cookies)"))),
        _ => {}
    }
    let (formats, subtitles) = renditions(&settings);
    if formats.is_empty() {
        return Err(ExtractError::login("HIDIVE: no stream (sign in with --cookies)"));
    }
    let id = format!("{title}/{key}");
    Ok(Extracted::Video(Media {
        title: id.clone(),
        id,
        extractor: "HiDive".into(),
        webpage_url: url.to_string(),
        formats,
        subtitles,
        http_headers: [("Referer".to_string(), url.to_string())].into(),
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_settings() {
        assert_eq!(parts("https://www.hidive.com/stream/the-comic-artist-and-his-assistants/s01e001"), Some(("the-comic-artist-and-his-assistants".into(), "s01e001".into())));
        assert!(!matches("https://www.hidive.com/tv/the-comic-artist"));
        let s = json!({"renditions": {
            "jpn_sub_en": {"bitrates": {"hls": "https://x/a.m3u8"}, "ccFiles": [["en", "English", "https://x/en.vtt"]]},
            "eng_dub_none": {"bitrates": {"hls": "https://x/b.m3u8"}, "ccFiles": [["en", "English", "https://x/en.vtt"]]}}});
        let (f, subs) = renditions(&s);
        assert_eq!(f.len(), 2);
        assert_eq!(subs["english"].len(), 1);
        assert!(f.iter().any(|f| f.language.as_deref() == Some("jpn") && f.format_note.as_deref() == Some("sub, en")));
    }
}
