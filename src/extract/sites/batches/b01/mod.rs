//! Batch 01 of sites ported from yt-dlp: Weibo, CHZZK, Apple Music Connect, xHamster.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod appleconnect;
mod chzzk;
mod weibo;
mod xhamster;

pub fn claims(url: &str) -> bool {
    weibo::matches(url) || chzzk::matches(url) || appleconnect::matches(url) || xhamster::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if weibo::matches(url) {
        return Some(weibo::extract(http, url).await);
    }
    if chzzk::matches(url) {
        return Some(chzzk::extract(http, url).await);
    }
    if appleconnect::matches(url) {
        return Some(appleconnect::extract(http, url).await);
    }
    if xhamster::matches(url) {
        return Some(xhamster::extract(http, url).await);
    }
    None
}
