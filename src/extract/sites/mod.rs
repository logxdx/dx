//! The site extractors and the order they are tried in. A link no site claims goes to `generic`.

pub mod generic;
pub mod youtube;

use super::{Extracted, Http, Result};

/// The extractors dx has, for `--list-extractors`.
pub const NAMES: &[&str] = &["youtube", "youtube:playlist", "youtube:tab", "youtube:search", "generic"];

/// Whether a dedicated extractor (not `generic`) handles `url`.
pub fn claims(url: &str) -> bool {
    youtube::matches(url)
}

pub async fn extract_once(http: &Http, url: &str) -> Result<Extracted> {
    if youtube::matches(url) {
        return youtube::extract(http, url).await;
    }
    generic::extract(http, url).await
}
