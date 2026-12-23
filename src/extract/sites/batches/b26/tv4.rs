//! TV4 Play (Sweden): a video (`tv4play.se/video/<id>/<slug>`, `/program/...`, `/film/<id>`, `/sport/<id>`,
//! `/iframe/video/<id>`, and old `tv4.se/<show>/klipp/<slug>-<id>` clips) through TV4's playback API: metadata from
//! `asset`, the HLS (and its DASH twin) from `play`. Most programmes need a TV4 account (LOGIN_REQUIRED without
//! `--cookies`) or play only in Sweden (GEO_BLOCKED); DRM-only titles answer DRM_PROTECTED.

use super::common::{captures, media};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Result};

const VALID: &str = r"^https?://(?:www\.)?(?:tv4\.se/[^/]+/klipp/.*-|tv4play\.se/(?:(?:program|barn)/(?:(?:[^/#?]+/){0,2}|[^?]+\?video_id=)|(?:iframe/)?video/|film/|sport/|))([0-9a-f]+)(?:[/?#]|$)";
const API: &str = "https://playback2.a2d.tv";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let asset = http
        .get_json_status(&format!("{API}/asset/{id}?service=tv4&device=browser&protocol=hls,dash&drm=widevine"), &[])
        .await
        .map(|(_, v)| v)
        .unwrap_or_default();
    let info = &asset["metadata"];
    let (status, play) = http.get_json_status(&format!("{API}/play/{id}?service=tv4&device=browser&protocol=hls"), &[]).await?;
    let manifest = jstr(&play, &["playbackItem", "manifestUrl"]);
    let Some(manifest) = manifest else {
        let msg = jstr(&play, &["message"]).or_else(|| jstr(&play, &["errorCode"])).unwrap_or_default().to_ascii_lowercase();
        if info["isDrmProtected"].as_bool() == Some(true) && !play["playbackItem"].is_object() && msg.contains("drm") {
            return Err(ExtractError::drm("TV4"));
        }
        if msg.contains("geo") || info["is_geo_restricted"].as_bool() == Some(true) && status == 403 {
            return Err(ExtractError::new("GEO_BLOCKED", "TV4: this video plays only in Sweden (try --proxy)"));
        }
        if status == 401 || msg.contains("login") || msg.contains("auth") || msg.contains("subscription") || msg.contains("tier") {
            return Err(ExtractError::login("TV4: this video needs a TV4 account (--cookies from a signed-in browser)"));
        }
        if status == 404 {
            return Err(ExtractError::unavailable("TV4: no such video"));
        }
        if info["isDrmProtected"].as_bool() == Some(true) {
            return Err(ExtractError::drm("TV4"));
        }
        return Err(ExtractError::unavailable(format!("TV4: no stream for this video ({status})")));
    };
    let mut formats = vec![Format::hls("hls", &manifest)];
    if manifest.contains(".m3u8") {
        let mut f = Format::dash("dash", &manifest.replace(".m3u8", ".mpd"));
        f.preference = Some(-1);
        formats.push(f);
    }
    let ts = jstr(info, &["broadcastDateTime"]).or_else(|| jstr(info, &["broadcast_date_time"])).and_then(|s| unix_from_iso(&s));
    let mut m = media(&id, &jstr(info, &["title"]).unwrap_or_else(|| id.clone()), "TV4", url, formats);
    m.description = jstr(info, &["description"]);
    m.duration = jnum(info, &["duration"]);
    m.timestamp = ts;
    m.upload_date = ts.map(date_from_unix);
    m.is_live = info["isLive"].as_bool();
    m.thumbnail = jstr(info, &["image"]);
    m.channel = jstr(info, &["seriesTitle"]);
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let id = |u: &str| captures(VALID, u).and_then(|c| c[1].clone());
        assert_eq!(id("http://www.tv4.se/kalla-fakta/klipp/kalla-fakta-5-english-subtitles-2491650").as_deref(), Some("2491650"));
        assert_eq!(id("https://www.tv4play.se/video/9d7569da9c02ace75cfa/onsdag-9-december-15-00").as_deref(), Some("9d7569da9c02ace75cfa"));
        assert_eq!(id("http://www.tv4play.se/iframe/video/3054113").as_deref(), Some("3054113"));
        assert_eq!(id("http://www.tv4play.se/sport/3060959").as_deref(), Some("3060959"));
        assert_eq!(id("http://www.tv4play.se/film/2378136").as_deref(), Some("2378136"));
        assert_eq!(id("http://www.tv4play.se/barn/looney-tunes?video_id=3062412").as_deref(), Some("3062412"));
        assert_eq!(id("http://www.tv4play.se/program/farang/3922081").as_deref(), Some("3922081"));
        assert_eq!(id("https://www.tv4play.se/program/nyheterna/avsnitt/13315940").as_deref(), Some("13315940"));
        assert!(!matches("https://www.tv4play.se/program/nyheterna"));
    }
}
