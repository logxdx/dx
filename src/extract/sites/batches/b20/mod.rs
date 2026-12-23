//! Batch 20 of sites ported from yt-dlp: LCI, OneFootball, the MTV Networks family (MTV, Comedy Central, South Park,
//! sharing `mtvservices`), the Zattoo family of IPTV services, TVPlay, Golem, GameStar, bpb, Deutschlandfunk, Sveriges
//! Radio, Il Post, Bundesliga, HSE.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod bpb;
mod bundesliga;
mod comedycentral;
mod common;
mod dlf;
mod gamestar;
mod golem;
mod hse;
mod ilpost;
mod lci;
mod mtv;
mod mtvservices;
mod onefootball;
mod southpark;
mod sverigesradio;
mod tvplay;
mod zattoo;

pub fn claims(url: &str) -> bool {
    lci::matches(url)
        || onefootball::matches(url)
        || mtv::matches(url)
        || comedycentral::matches(url)
        || southpark::matches(url)
        || zattoo::matches(url)
        || tvplay::matches(url)
        || golem::matches(url)
        || gamestar::matches(url)
        || bpb::matches(url)
        || dlf::matches(url)
        || sverigesradio::matches(url)
        || ilpost::matches(url)
        || bundesliga::matches(url)
        || hse::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if lci::matches(url) {
        return Some(lci::extract(http, url).await);
    }
    if onefootball::matches(url) {
        return Some(onefootball::extract(http, url).await);
    }
    if mtv::matches(url) {
        return Some(mtv::extract(http, url).await);
    }
    if comedycentral::matches(url) {
        return Some(comedycentral::extract(http, url).await);
    }
    if southpark::matches(url) {
        return Some(southpark::extract(http, url).await);
    }
    if zattoo::matches(url) {
        return Some(zattoo::extract(http, url).await);
    }
    if tvplay::matches(url) {
        return Some(tvplay::extract(http, url).await);
    }
    if golem::matches(url) {
        return Some(golem::extract(http, url).await);
    }
    if gamestar::matches(url) {
        return Some(gamestar::extract(http, url).await);
    }
    if bpb::matches(url) {
        return Some(bpb::extract(http, url).await);
    }
    if dlf::matches(url) {
        return Some(dlf::extract(http, url).await);
    }
    if sverigesradio::matches(url) {
        return Some(sverigesradio::extract(http, url).await);
    }
    if ilpost::matches(url) {
        return Some(ilpost::extract(http, url).await);
    }
    if bundesliga::matches(url) {
        return Some(bundesliga::extract(http, url).await);
    }
    if hse::matches(url) {
        return Some(hse::extract(http, url).await);
    }
    None
}
