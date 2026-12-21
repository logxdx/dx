//! The site extractors and the order they are tried in. A link no site claims goes to `generic`.
//!
//! Every site module has the same two functions: `matches(url) -> bool` and
//! `async extract(http, url) -> Result<Extracted>`.

pub mod archive_org;
pub mod bandcamp;
pub mod bilibili;
pub mod bluesky;
pub mod dailymotion;
pub mod generic;
pub mod imgur;
pub mod instagram;
pub mod reddit;
pub mod soundcloud;
pub mod streamable;
pub mod tiktok;
pub mod twitch;
pub mod twitter;
pub mod vimeo;
pub mod youtube;

use super::{Extracted, Http, Result};

/// The extractors dx has, for `dx extractors`.
pub const NAMES: &[&str] = &[
    "youtube", "youtube:playlist", "youtube:tab", "youtube:search", "vimeo", "dailymotion", "twitch", "streamable",
    "twitter", "reddit", "bluesky", "tiktok", "instagram", "soundcloud", "bandcamp", "archive.org", "bilibili",
    "imgur", "generic",
];

macro_rules! route {
    ($url:expr, $http:expr, $($site:ident),+) => {
        $( if $site::matches($url) { return $site::extract($http, $url).await; } )+
    };
}

/// Whether a dedicated extractor (not `generic`) handles `url`.
pub fn claims(url: &str) -> bool {
    youtube::matches(url)
        || vimeo::matches(url)
        || dailymotion::matches(url)
        || twitch::matches(url)
        || streamable::matches(url)
        || twitter::matches(url)
        || reddit::matches(url)
        || bluesky::matches(url)
        || tiktok::matches(url)
        || instagram::matches(url)
        || soundcloud::matches(url)
        || bandcamp::matches(url)
        || archive_org::matches(url)
        || bilibili::matches(url)
        || imgur::matches(url)
}

pub async fn extract_once(http: &Http, url: &str) -> Result<Extracted> {
    route!(
        url, http, youtube, vimeo, dailymotion, twitch, streamable, twitter, reddit, bluesky, tiktok, instagram,
        soundcloud, bandcamp, archive_org, bilibili, imgur
    );
    generic::extract(http, url).await
}
