//! ICI TOU.TV (`ici.tou.tv/<show>[/S<n>E<n>|/S<n>C<n>]`): the presentation API names the Radio-Canada media
//! (`IdMedia`, `AppCode`), handed to dx's Radio-Canada extractor as `radiocanada:<app>:<id>` (as yt-dlp's TouTv
//! subclasses RadioCanada). Canada only for most media; yt-dlp's password sign-in is not ported (premium titles answer
//! LOGIN_REQUIRED there). The presentation API (version 4) now answers "426 Upgrade Required": EXTRACTOR_FAILED.

use super::common::{get_text_status, re};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;
use std::sync::OnceLock;

const CLIENT_KEY: &str = "90505c8d-9c34-4f34-8da1-3a85bdc6d4f4";

fn path(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://ici\.tou\.tv/([a-zA-Z0-9_-]+(?:/S[0-9]+[EC][0-9]+)?)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    path(url).is_some()
}

/// The Radio-Canada link of the presentation answer.
fn media_link(meta: &Value) -> Option<String> {
    let id = jstr(meta, &["IdMedia"])?;
    let app = jstr(meta, &["AppCode"]).unwrap_or_else(|| "toutv".into());
    Some(format!("radiocanada:{app}:{id}"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let p = path(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://services.radio-canada.ca/toutv/presentation/{p}?client_key={CLIENT_KEY}&device=web&version=4");
    let (status, _, body) = get_text_status(http, &api, &[]).await?;
    match status {
        426 => return Err(ExtractError::new("EXTRACTOR_FAILED", "ICI TOU.TV: the presentation API this extractor uses was retired (426 Upgrade Required)")),
        404 => return Err(ExtractError::unavailable("ICI TOU.TV: no such title")),
        s if s >= 400 => return Err(ExtractError::new("HTTP_STATUS", format!("ICI TOU.TV: the presentation API answered {s}"))),
        _ => {}
    }
    let meta: Value = serde_json::from_str(&body).map_err(|e| ExtractError::parse(format!("ICI TOU.TV: not JSON ({e})")))?;
    let link = media_link(&meta).ok_or_else(|| ExtractError::unavailable("ICI TOU.TV: this page has no playable media (a show page: open an episode)"))?;
    Ok(Extracted::Url { url: link })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(path("http://ici.tou.tv/garfield-tout-court/S2015E17").as_deref(), Some("garfield-tout-court/S2015E17"));
        assert_eq!(path("https://ici.tou.tv/l-age-adulte/S01C501").as_deref(), Some("l-age-adulte/S01C501"));
        assert_eq!(path("http://ici.tou.tv/hackers").as_deref(), Some("hackers"));
        assert!(!matches("https://ici.radio-canada.ca/tele"));
        assert_eq!(media_link(&json!({"IdMedia": "122017", "AppCode": "toutv"})).as_deref(), Some("radiocanada:toutv:122017"));
    }
}
