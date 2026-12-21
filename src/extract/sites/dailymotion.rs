//! dailymotion (not written yet: claims no links, so they fall through to the generic extractor).

use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(_url: &str) -> bool {
    false
}

pub async fn extract(_http: &Http, url: &str) -> Result<Extracted> {
    Err(ExtractError::unsupported(url))
}
