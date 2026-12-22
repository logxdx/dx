//! Batch 15 of sites ported from yt-dlp: Nobel Prize, Laracasts, TUM-Live, muse.ai, MuseScore, Newgrounds, Acast,
//! Audiomack, BandLab, ReverbNation, Peloton, Groupon, Beeg, CAM4, BerufeTV.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod acast;
mod audiomack;
mod bandlab;
mod beeg;
mod berufetv;
mod cam4;
mod common;
mod groupon;
mod laracasts;
mod museai;
mod musescore;
mod newgrounds;
mod nobelprize;
mod peloton;
mod rbgtum;
mod reverbnation;

pub fn claims(url: &str) -> bool {
    nobelprize::matches(url)
        || laracasts::matches(url)
        || rbgtum::matches(url)
        || museai::matches(url)
        || musescore::matches(url)
        || newgrounds::matches(url)
        || acast::matches(url)
        || audiomack::matches(url)
        || bandlab::matches(url)
        || reverbnation::matches(url)
        || peloton::matches(url)
        || groupon::matches(url)
        || beeg::matches(url)
        || cam4::matches(url)
        || berufetv::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if nobelprize::matches(url) {
        return Some(nobelprize::extract(http, url).await);
    }
    if laracasts::matches(url) {
        return Some(laracasts::extract(http, url).await);
    }
    if rbgtum::matches(url) {
        return Some(rbgtum::extract(http, url).await);
    }
    if museai::matches(url) {
        return Some(museai::extract(http, url).await);
    }
    if musescore::matches(url) {
        return Some(musescore::extract(http, url).await);
    }
    if newgrounds::matches(url) {
        return Some(newgrounds::extract(http, url).await);
    }
    if acast::matches(url) {
        return Some(acast::extract(http, url).await);
    }
    if audiomack::matches(url) {
        return Some(audiomack::extract(http, url).await);
    }
    if bandlab::matches(url) {
        return Some(bandlab::extract(http, url).await);
    }
    if reverbnation::matches(url) {
        return Some(reverbnation::extract(http, url).await);
    }
    if peloton::matches(url) {
        return Some(peloton::extract(http, url).await);
    }
    if groupon::matches(url) {
        return Some(groupon::extract(http, url).await);
    }
    if beeg::matches(url) {
        return Some(beeg::extract(http, url).await);
    }
    if cam4::matches(url) {
        return Some(cam4::extract(http, url).await);
    }
    if berufetv::matches(url) {
        return Some(berufetv::extract(http, url).await);
    }
    None
}
