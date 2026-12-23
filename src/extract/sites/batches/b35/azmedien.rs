//! AZ Medien's TV stations (TeleZüri, TeleBärn, Tele M1, TVO: `<station>/<show>/<slug>-<n>[#video=<kaltura id>]`):
//! the page's Apollo state names a Kaltura entry of partner 1719221, played by dx's Kaltura extractor.

use super::common::{js_object_after, re};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::Value;
use std::sync::OnceLock;

const PARTNER: &str = "1719221";

/// (display id, Kaltura entry id from the `#video=` fragment).
fn ids(url: &str) -> Option<(String, Option<String>)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(
        &RE,
        r"^https?://(?:www\.|tv\.)?(?:telezueri\.ch|telebaern\.tv|telem1\.ch|tvo-online\.ch)/[^/?#]+/([^/?#]+-\d+)(?:#video=([_0-9a-z]+))?",
    )
    .captures(url)?;
    Some((c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())))
}

pub fn matches(url: &str) -> bool {
    ids(url).is_some()
}

fn kaltura_id(state: &Value) -> Option<String> {
    state.as_object()?.values().find(|v| v["__typename"] == "KalturaData").and_then(|v| jstr(v, &["kalturaId"]))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, entry) = ids(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let entry = match entry {
        Some(e) => e,
        None => {
            let (_, page) = http.get_text(url, &[]).await?;
            let state = js_object_after(&page, r"window\.__APOLLO_STATE__\s*=")
                .ok_or_else(|| ExtractError::parse("AZ Medien: no player data on this page (the station's site may have changed)"))?;
            kaltura_id(&state).ok_or_else(|| ExtractError::unavailable("AZ Medien: no video on this page"))?
        }
    };
    Ok(Extracted::Url { url: crate::extract::sites::kaltura::canonical(PARTNER, &entry) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links() {
        assert_eq!(
            ids("https://tv.telezueri.ch/sonntalk/bundesrats-vakanzen-eu-rahmenabkommen-133214569"),
            Some(("bundesrats-vakanzen-eu-rahmenabkommen-133214569".into(), None))
        );
        assert_eq!(
            ids("https://www.telebaern.tv/telebaern-news/montag-1-oktober-2018-ganze-sendung-133531189#video=0_7xjo9lf1").unwrap().1.as_deref(),
            Some("0_7xjo9lf1")
        );
        assert!(!matches("https://www.telezueri.ch/sendungen/sonntalk/play/190131688"));
        let s = json!({"A:1": {"__typename": "X"}, "K:2": {"__typename": "KalturaData", "kalturaId": "1_anruz3wy"}});
        assert_eq!(kaltura_id(&s).as_deref(), Some("1_anruz3wy"));
        assert!(crate::extract::sites::kaltura::matches(&crate::extract::sites::kaltura::canonical(PARTNER, "1_anruz3wy")));
    }
}
