//! Eurosport video pages (`eurosport.com/<sport>/<...>/<slug>_vid<n>/video.shtml` and the national sites: .de, .dk,
//! .es, .fr, .hu, .it, .nl, .no, .ro, .com.tr, eurosport.tvn24.pl). An anonymous token from Eurosport's direct API
//! opens the playback info of `eurosport-vid<n>` (HLS and DASH); the title and description come from the page's
//! JSON-LD when the page answers, else from the link.

use super::common::{get_status, is_challenge, re, set_time, slug_title};
use crate::extract::util::{json_ld, jstr, meta, parse_duration, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

const API: &str = "https://eu3-prod-direct.eurosport.com";

/// (slug, `vid<n>`) of a video link.
fn video_id(url: &str) -> Option<(String, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^https?://(?:(?:(?:www|espanol)\.)?eurosport\.(?:com(?:\.tr)?|de|dk|es|fr|hu|it|nl|no|ro)|eurosport\.tvn24\.pl)/[\w-]+/(?:[\w-]+/[\d-]+/)?([\w.-]+)_(vid\d+)",
    )
    .captures(url)?;
    Some((c[1].to_string(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (slug, display) = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let token = http.get_json(&format!("{API}/token?realm=eurosport"), &[]).await?;
    let token = jstr(&token, &["data", "attributes", "token"]).ok_or_else(|| ExtractError::parse("Eurosport: no access token"))?;
    let bearer = format!("Bearer {token}");
    let (status, info) = http
        .get_json_status(&format!("{API}/playback/v2/videoPlaybackInfo/sourceSystemId/eurosport-{display}?usePreAuth=true"), &[("Authorization", &bearer)])
        .await?;
    if status >= 400 {
        let err = &info["errors"][0];
        let msg = jstr(err, &["detail"]).or_else(|| jstr(err, &["code"])).unwrap_or_else(|| format!("the playback API answered {status}"));
        let code = jstr(err, &["code"]).unwrap_or_default().to_ascii_lowercase();
        return Err(if code.contains("geo") || msg.to_ascii_lowercase().contains("country") || msg.to_ascii_lowercase().contains("region") {
            ExtractError::new("GEO_BLOCKED", format!("Eurosport: {msg} (try --proxy)"))
        } else if status == 404 {
            ExtractError::unavailable("Eurosport: video not found")
        } else {
            ExtractError::unavailable(format!("Eurosport: {msg}"))
        });
    }
    let data = &info["data"];
    let attrs = &data["attributes"];
    if attrs["protection"]["drmEnabled"].as_bool() == Some(true) {
        return Err(ExtractError::drm("Eurosport"));
    }
    let mut formats = Vec::new();
    if let Some(u) = jstr(attrs, &["streaming", "hls", "url"]) {
        formats.push(Format::hls("hls", &u));
    }
    if let Some(u) = jstr(attrs, &["streaming", "dash", "url"]) {
        formats.push(Format::dash("dash", &u));
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Eurosport: no stream for this video"));
    }
    let id = jstr(data, &["id"]).unwrap_or_else(|| display.clone());
    let mut m = Media { id, title: slug_title(&slug), extractor: "Eurosport".into(), webpage_url: url.into(), formats, ..Default::default() };
    // The page is only for the metadata: some regions get Akamai's "Access Denied" for it, not for the video.
    if let Ok((200, _, html)) = get_status(http, url, &[]).await {
        if !is_challenge(&html) {
            let ld = json_ld(&html).into_iter().find(|v| v["@type"] == "VideoObject");
            if let Some(t) = ld.as_ref().and_then(|l| jstr(l, &["name"])).or_else(|| meta(&html, &["og:title"])) {
                m.title = t;
            }
            m.description = ld.as_ref().and_then(|l| jstr(l, &["description"])).or_else(|| meta(&html, &["og:description", "description"]));
            m.duration = ld.as_ref().and_then(|l| jstr(l, &["duration"])).and_then(|d| parse_duration(&d));
            m.thumbnail = ld.as_ref().and_then(|l| jstr(l, &["thumbnailUrl"]).or_else(|| jstr(l, &["thumbnailUrl", "0"]))).or_else(|| meta(&html, &["og:image"]));
            set_time(&mut m, ld.as_ref().and_then(|l| jstr(l, &["uploadDate"])).and_then(|d| unix_from_iso(&d)));
        }
    }
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let (slug, id) = video_id("https://www.eurosport.com/tennis/roland-garros/2022/highlights-rafael-nadal-brushes-aside-caper-ruud-to-win-record-extending-14th-french-open-title_vid1694147/video.shtml").unwrap();
        assert_eq!(id, "vid1694147");
        assert!(slug.starts_with("highlights-rafael-nadal"));
        for u in [
            "https://www.eurosport.com/football/last-year-s-semi-final-pain-was-still-there-pep-guardiola-after-man-city-reach-cl-final_vid1914115/video.shtml",
            "https://www.eurosport.de/radsport/vuelta-a-espana/2024/vuelta-a-espana-2024-wout-van-aert-und-co.-verzweifeln-an-mcnulty-zeitfahr-krimi-in-lissabon_vid2219478/video.shtml",
            "https://www.eurosport.no/golf/fedex-st-jude-championship/2024/ligger-pa-andreplass-sa-skjer-dette-drama_vid30000618/video.shtml",
            "https://www.eurosport.com.tr/hentbol/olympic-games-paris-2024/2024/paris-2024-denmark-ile-germany-olimpiyatlarin-onemli-anlari_vid2215836/video.shtml",
            "https://eurosport.tvn24.pl/kolarstwo/tour-de-france-kobiet/2024/kasia-niewiadoma-przed-ostatnim-8.-etapem-tour-de-france-kobiet_vid2219765/video.shtml",
        ] {
            assert!(matches(u), "{u}");
        }
        assert!(!matches("https://www.eurosport.com/tennis/"));
        assert!(!matches("https://www.eurosport.com/tennis/some-story_sto123/story.shtml"));
    }
}
