//! Batch 05 of sites ported from yt-dlp (empty until a port fills it).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

pub fn claims(_url: &str) -> bool {
    false
}

pub async fn extract(_http: &Http, _url: &str) -> Option<Result<Extracted>> {
    None
}
