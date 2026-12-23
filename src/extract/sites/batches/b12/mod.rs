//! Batch 12 of sites ported from yt-dlp: US and Canadian TV networks and news sites. Discovery's disco-api family
//! (DPlay, discovery+, TLC, HGTV, Food Network, ... in `dplay`), A+E Networks, NFL, NHL, FOX Sports, ABC/Disney's
//! go.com sites, HBO, HGTV shows, Tubi, CTV News, Radio-Canada, TMZ, the Boston Globe, Breitbart, Metacritic,
//! Rotten Tomatoes, and ThePlatform releases and feeds (on top of `b04/theplatform.rs`).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod aenetworks;
mod bostonglobe;
mod breitbart;
mod common;
mod ctvnews;
mod dplay;
mod foxsports;
mod go;
mod hbo;
mod hgtv;
mod metacritic;
mod nfl;
mod nhl;
mod radiocanada;
mod rottentomatoes;
mod theplatform;
mod tmz;
mod tubitv;

pub fn claims(url: &str) -> bool {
    theplatform::matches(url)
        || aenetworks::matches(url)
        || dplay::matches(url)
        || nfl::matches(url)
        || nhl::matches(url)
        || foxsports::matches(url)
        || go::matches(url)
        || hbo::matches(url)
        || hgtv::matches(url)
        || tubitv::matches(url)
        || ctvnews::matches(url)
        || radiocanada::matches(url)
        || breitbart::matches(url)
        || metacritic::matches(url)
        || rottentomatoes::matches(url)
        || tmz::matches(url)
        || bostonglobe::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if theplatform::matches(url) {
        return Some(theplatform::extract(http, url).await);
    }
    if aenetworks::matches(url) {
        return Some(aenetworks::extract(http, url).await);
    }
    if dplay::matches(url) {
        return Some(dplay::extract(http, url).await);
    }
    if nfl::matches(url) {
        return Some(nfl::extract(http, url).await);
    }
    if nhl::matches(url) {
        return Some(nhl::extract(http, url).await);
    }
    if foxsports::matches(url) {
        return Some(foxsports::extract(http, url).await);
    }
    if go::matches(url) {
        return Some(go::extract(http, url).await);
    }
    if hbo::matches(url) {
        return Some(hbo::extract(http, url).await);
    }
    if hgtv::matches(url) {
        return Some(hgtv::extract(http, url).await);
    }
    if tubitv::matches(url) {
        return Some(tubitv::extract(http, url).await);
    }
    if ctvnews::matches(url) {
        return Some(ctvnews::extract(http, url).await);
    }
    if radiocanada::matches(url) {
        return Some(radiocanada::extract(http, url).await);
    }
    if breitbart::matches(url) {
        return Some(breitbart::extract(http, url).await);
    }
    if metacritic::matches(url) {
        return Some(metacritic::extract(http, url).await);
    }
    if rottentomatoes::matches(url) {
        return Some(rottentomatoes::extract(http, url).await);
    }
    if tmz::matches(url) {
        return Some(tmz::extract(http, url).await);
    }
    if bostonglobe::matches(url) {
        // None: no Brightcove player there, so the page scan looks at it.
        return bostonglobe::extract(http, url).await;
    }
    None
}
