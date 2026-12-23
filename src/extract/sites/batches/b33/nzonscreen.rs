//! NZ On Screen (`nzonscreen.com/title/<slug>`, which now redirects to `/<section>/<slug>/`): the old pages carried a
//! `data-video-config` with H.264 files (yt-dlp's reading); today's pages play a Brightcove video named in the page's
//! Next.js data (`video_id`, `account_id`, `player_id`) with a JWT from the site's playback API. When this was
//! ported every source of those videos was DRM-protected (FairPlay, Widevine, PlayReady), so they answer DRM_PROTECTED.

use super::common::{brightcove_token, cap, next_flight};
use crate::extract::util::{html_title, html_unescape, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

fn slug(url: &str) -> Option<String> {
    cap(r"^https?://www\.nzonscreen\.com/title/([^/?#]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

/// The old player config's H.264 files.
fn config_formats(c: &Value) -> Vec<Format> {
    let mut out = Vec::new();
    for (id, key) in [("lo", "lo_res"), ("hi", "hi_res")] {
        let Some(u) = jstr(c, &["h264", key]).filter(|u| u.starts_with("http")) else { continue };
        let mut f = Format::http(id, &u, "mp4");
        if id == "hi" {
            f.height = jnum(c, &["height"]).map(|x| x as u32);
            f.width = jnum(c, &["width"]).map(|x| x as u32);
        }
        let mb_key = format!("{key}_mb");
        f.filesize_approx = jnum(c, &["h264", mb_key.as_str()]).map(|mb| (mb * 1024.0 * 1024.0) as u64);
        f.preference = Some(if id == "hi" { 1 } else { 0 });
        f.http_headers.insert("Referer".into(), "https://www.nzonscreen.com/".into());
        out.push(f);
    }
    out
}

/// The Brightcove video of today's pages: (account, player, video).
fn brightcove(html: &str) -> Option<(String, String, String)> {
    let flight = next_flight(html);
    let text = if flight.is_empty() { html.to_string() } else { flight };
    let video = cap(r#""video_id":"(\d+)""#, &text, "")?;
    let account = cap(r#""account_id":"(\d+)""#, &text, "")?;
    let player = cap(r#""player_id":"([\w-]+)""#, &text, "").unwrap_or_else(|| "default".into());
    Some((account, player, video))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (final_url, html) = http.get_text(url, &[]).await?;
    if let Some(cfg) = cap(r"data-video-config='([^']+)'", &html, "") {
        let c: Value = serde_json::from_str(&html_unescape(&cfg)).map_err(|_| ExtractError::parse("NZ On Screen: unreadable video config"))?;
        let formats = config_formats(&c);
        return Ok(Extracted::Video(Media {
            id: jstr(&c, &["uuid"]).unwrap_or(id.clone()),
            title: jstr(&c, &["label"]).map(|t| t.trim().to_string()).or_else(|| html_title(&html).map(|t| t.trim_end_matches(" | NZ On Screen").to_string())).unwrap_or(id),
            extractor: "NZOnScreen".into(),
            webpage_url: url.to_string(),
            description: jstr(&c, &["description"]).map(|d| d.trim().to_string()),
            thumbnail: jstr(&c, &["thumbnail", "path"]),
            duration: jnum(&c, &["duration"]),
            formats,
            ..Default::default()
        }));
    }
    if let Some((account, player, video)) = brightcove(&html) {
        // The player asks the site for a playback JWT, then calls Brightcove's edge-auth API with it.
        let body = json!({"eventType": "play", "platform": "web", "name": "NZOS Web Player", "appVersion": "1.0.0",
            "device": {"deviceId": "dx", "deviceType": "desktop", "userAgent": http.user_agent}});
        let p = http.post_json(&format!("https://www.nzonscreen.com/api/v3/user/playback/{video}"), &body, &[("Referer", &final_url)]).await?;
        let jwt = jstr(&p, &["content", "jwtToken"]).ok_or_else(|| ExtractError::unavailable("NZ On Screen: no playback token for this title"))?;
        let mut m = brightcove_token(http, &account, &player, "default", &video, &jwt, &final_url).await?;
        m.extractor = "NZOnScreen".into();
        m.webpage_url = final_url;
        m.id = video;
        return Ok(Extracted::Video(m));
    }
    Err(ExtractError::unavailable("NZ On Screen: no video on this page"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert_eq!(slug("https://www.nzonscreen.com/title/shoop-shoop-diddy-wop-cumma-cumma-wang-dang-1982").as_deref(), Some("shoop-shoop-diddy-wop-cumma-cumma-wang-dang-1982"));
        assert!(!matches("https://nzonscreen.com/title/x"));
        assert!(!matches("https://www.nzonscreen.com/all-music-videos/x/"));
    }

    #[test]
    fn players() {
        let html = r#"<script>self.__next_f.push([1,"{\"video_id\":\"6393335266112\",\"video_slug\":\"m\",\"account_id\":\"6416036801001\",\"player_id\":\"default\"}"])</script>"#;
        assert_eq!(brightcove(html), Some(("6416036801001".into(), "default".into(), "6393335266112".into())));
        let f = config_formats(&json!({"h264": {"lo_res": "https://x/lo.mp4", "hi_res": "https://x/hi.mp4", "hi_res_mb": 2.0}, "height": 576, "width": 720}));
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].height, Some(576));
        assert_eq!(f[1].filesize_approx, Some(2 * 1024 * 1024));
    }
}
