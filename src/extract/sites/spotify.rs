//! Spotify (`open.spotify.com`): its music and its own podcast streams are DRM-protected, which dx doesn't download;
//! this only says so instead of a generic page scan. (A show that is also published as a public RSS feed can be
//! downloaded from that feed or from its Apple Podcasts page.)

use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(url: &str) -> bool {
    host(url) == "open.spotify.com" && !path_parts(url).is_empty()
}

pub async fn extract(_http: &Http, _url: &str) -> Result<Extracted> {
    Err(ExtractError::drm("Spotify"))
}
