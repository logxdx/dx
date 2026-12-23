//! PGA TOUR videos (`pgatour.com/video/<category>/<id>/<slug>`, TOURCast shots with a `T` before the id): Brightcove
//! videos in the site's two accounts, played by dx's Brightcove extractor.

use super::common::{brightcove_link, re};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

/// (is TOURCast, Brightcove video id).
fn video(url: &str) -> Option<(bool, String)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?pgatour\.com/video/[\w-]+/(T)?(\d+)").captures(url)?;
    Some((c.get(1).is_some(), c[2].to_string()))
}

pub fn matches(url: &str) -> bool {
    video(url).is_some()
}

/// The Brightcove link (accounts and players from the site's `_app` script).
fn link(tourcast: bool, id: &str) -> String {
    if tourcast {
        brightcove_link("6116716431001", "Vsd5Umu8r", id)
    } else {
        brightcove_link("6082840763001", "FWIBYMBPj", id)
    }
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    let (tc, id) = video(url).ok_or_else(|| ExtractError::unsupported(url))?;
    Ok(Extracted::Url { url: link(tc, &id) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let (tc, id) = video("https://www.pgatour.com/video/competition/T6322447785112/adam-hadwin-2023-the-players-round-4-18th-hole-shot-1").unwrap();
        assert!(tc);
        assert_eq!(link(tc, &id), "https://players.brightcove.net/6116716431001/Vsd5Umu8r_default/index.html?videoId=6322447785112");
        let (tc, id) = video("https://www.pgatour.com/video/features/6322506425112/follow-the-players-trophy-on-championship-sunday").unwrap();
        assert_eq!(link(tc, &id), "https://players.brightcove.net/6082840763001/FWIBYMBPj_default/index.html?videoId=6322506425112");
        assert!(!matches("https://www.pgatour.com/video"));
    }
}
