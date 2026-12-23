//! VTM (Belgium, DPG Media): a video page (`vtm.be/<slug>~v<uuid>`). The page's Apollo state names the video's
//! MyChannels id, handed to dx's MyChannels (Medialaan) extractor. VTM shows its videos only to signed-in viewers
//! (`authId` cookie, through `--cookies`), so without one the answer is LOGIN_REQUIRED.

use super::common::captures;
use crate::extract::util::{json_after, jstr};
use crate::extract::{ExtractError, Extracted, Http, Result};

const VALID: &str = r"^https?://(?:www\.)?vtm\.be/[^/?#]+~v([\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12})";

pub fn matches(url: &str) -> bool {
    captures(VALID, url).is_some()
}

/// The MyChannels id of video `uuid` in the page's Apollo state.
fn mychannels_id(html: &str, uuid: &str) -> Option<String> {
    let state = json_after(html, "window.__APOLLO_STATE__")?;
    jstr(&state, &[&format!("Video:{{\"uuid\":\"{uuid}\"}}"), "myChannelsVideo"])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let uuid = captures(VALID, url).and_then(|c| c[1].clone()).ok_or_else(|| ExtractError::unsupported(url))?;
    let signed_in = http.cookie_header("https://vtm.be/").is_some_and(|c| c.split("; ").any(|p| p.starts_with("authId=")));
    if !signed_in {
        return Err(ExtractError::login("VTM: sign in on vtm.be and pass its cookies (--cookies)"));
    }
    let (_, html) = http.get_text(url, &[]).await?;
    let id = mychannels_id(&html, &uuid).ok_or_else(|| ExtractError::unavailable("VTM: no video on this page"))?;
    Ok(Extracted::Url { url: format!("https://mychannels.video/embed/{id}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_state() {
        let u = "https://vtm.be/gast-vernielt-genkse-hotelkamer~ve7534523-279f-4b4d-a5c9-a33ffdbe23e1";
        assert_eq!(captures(VALID, u).unwrap()[1].as_deref(), Some("e7534523-279f-4b4d-a5c9-a33ffdbe23e1"));
        assert!(!matches("https://vtm.be/vtm-nieuws"));
        let html = r#"<script>window.__APOLLO_STATE__ = {"Video:{\"uuid\":\"e7534523-279f-4b4d-a5c9-a33ffdbe23e1\"}":{"myChannelsVideo":"192445"}};</script>"#;
        assert_eq!(mychannels_id(html, "e7534523-279f-4b4d-a5c9-a33ffdbe23e1").as_deref(), Some("192445"));
    }
}
