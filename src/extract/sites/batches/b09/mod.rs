//! Batch 09 of sites ported from yt-dlp: Vox Media (The Verge, Vox, ...), National Geographic TV, LEGO, FOX, HuffPost
//! Live, BuzzFeed, IGN, Inc., The Hollywood Reporter, Disney, GameSpot, Genius, Google Nest cameras and the U.S.
//! Senate's hearing player.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod buzzfeed;
mod common;
mod disney;
mod fox;
mod gamespot;
mod genius;
mod hollywoodreporter;
mod huffpost;
mod ign;
mod inc;
mod lego;
mod nationalgeographic;
mod nest;
mod senategov;
mod voxmedia;

pub fn claims(url: &str) -> bool {
    voxmedia::matches(url)
        || nationalgeographic::matches(url)
        || lego::matches(url)
        || fox::matches(url)
        || huffpost::matches(url)
        || buzzfeed::matches(url)
        || ign::matches(url)
        || inc::matches(url)
        || hollywoodreporter::matches(url)
        || disney::matches(url)
        || gamespot::matches(url)
        || genius::matches(url)
        || nest::matches(url)
        || senategov::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if voxmedia::matches(url) {
        return Some(voxmedia::extract(http, url).await);
    }
    if nationalgeographic::matches(url) {
        return Some(nationalgeographic::extract(http, url).await);
    }
    if lego::matches(url) {
        return Some(lego::extract(http, url).await);
    }
    if fox::matches(url) {
        return Some(fox::extract(http, url).await);
    }
    if huffpost::matches(url) {
        return Some(huffpost::extract(http, url).await);
    }
    if buzzfeed::matches(url) {
        return Some(buzzfeed::extract(http, url).await);
    }
    if ign::matches(url) {
        return Some(ign::extract(http, url).await);
    }
    if inc::matches(url) {
        return Some(inc::extract(http, url).await);
    }
    if hollywoodreporter::matches(url) {
        return Some(hollywoodreporter::extract(http, url).await);
    }
    if disney::matches(url) {
        return Some(disney::extract(http, url).await);
    }
    if gamespot::matches(url) {
        return Some(gamespot::extract(http, url).await);
    }
    if genius::matches(url) {
        return Some(genius::extract(http, url).await);
    }
    if nest::matches(url) {
        return Some(nest::extract(http, url).await);
    }
    if senategov::matches(url) {
        return Some(senategov::extract(http, url).await);
    }
    None
}
