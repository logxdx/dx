//! Batch 23 of sites ported from yt-dlp: US, UK and Canadian TV, sport and news. GB News, Mediaite, NFHS Network,
//! NASCAR Classics, ABC's owned stations, Eurosport, WWE, PGA TOUR, Giant Bomb, Cracked, This Old House, Nick (on a
//! copy of batch 20's MTV Networks code), Adult Swim, MLS, The Daily Wire, America's Test Kitchen (with Zype), AMC
//! Networks, CP24 (9c9media), STV Player, TVA Nouvelles, Wimbledon, the NFB and DFB-TV. Brightcove-hosted sites hand
//! their videos to dx's Brightcove extractor.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod abcotvs;
mod adultswim;
mod americastestkitchen;
mod amcnetworks;
mod common;
mod cp24;
mod cracked;
mod dailywire;
mod dfb;
mod eurosport;
mod gbnews;
mod giantbomb;
mod mediaite;
mod mlssoccer;
mod mtvservices;
mod nascar;
mod nfb;
mod nfhsnetwork;
mod nick;
mod pgatour;
mod stv;
mod thisoldhouse;
mod tvanouvelles;
mod wimbledon;
mod wwe;

pub fn claims(url: &str) -> bool {
    gbnews::matches(url)
        || mediaite::matches(url)
        || nfhsnetwork::matches(url)
        || nascar::matches(url)
        || abcotvs::matches(url)
        || eurosport::matches(url)
        || wwe::matches(url)
        || pgatour::matches(url)
        || giantbomb::matches(url)
        || cracked::matches(url)
        || thisoldhouse::matches(url)
        || nick::matches(url)
        || adultswim::matches(url)
        || mlssoccer::matches(url)
        || dailywire::matches(url)
        || americastestkitchen::matches(url)
        || amcnetworks::matches(url)
        || cp24::matches(url)
        || stv::matches(url)
        || tvanouvelles::matches(url)
        || wimbledon::matches(url)
        || nfb::matches(url)
        || dfb::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if gbnews::matches(url) {
        return Some(gbnews::extract(http, url).await);
    }
    if mediaite::matches(url) {
        return Some(mediaite::extract(http, url).await);
    }
    if nfhsnetwork::matches(url) {
        return Some(nfhsnetwork::extract(http, url).await);
    }
    if nascar::matches(url) {
        return Some(nascar::extract(http, url).await);
    }
    if abcotvs::matches(url) {
        return Some(abcotvs::extract(http, url).await);
    }
    if eurosport::matches(url) {
        return Some(eurosport::extract(http, url).await);
    }
    if wwe::matches(url) {
        return Some(wwe::extract(http, url).await);
    }
    if pgatour::matches(url) {
        return Some(pgatour::extract(http, url).await);
    }
    if giantbomb::matches(url) {
        return Some(giantbomb::extract(http, url).await);
    }
    if cracked::matches(url) {
        return Some(cracked::extract(http, url).await);
    }
    if thisoldhouse::matches(url) {
        return Some(thisoldhouse::extract(http, url).await);
    }
    if nick::matches(url) {
        return Some(nick::extract(http, url).await);
    }
    if adultswim::matches(url) {
        return Some(adultswim::extract(http, url).await);
    }
    if mlssoccer::matches(url) {
        return Some(mlssoccer::extract(http, url).await);
    }
    if dailywire::matches(url) {
        return Some(dailywire::extract(http, url).await);
    }
    if americastestkitchen::matches(url) {
        return Some(americastestkitchen::extract(http, url).await);
    }
    if amcnetworks::matches(url) {
        return Some(amcnetworks::extract(http, url).await);
    }
    if cp24::matches(url) {
        return Some(cp24::extract(http, url).await);
    }
    if stv::matches(url) {
        return Some(stv::extract(http, url).await);
    }
    if tvanouvelles::matches(url) {
        return Some(tvanouvelles::extract(http, url).await);
    }
    if wimbledon::matches(url) {
        return Some(wimbledon::extract(http, url).await);
    }
    if nfb::matches(url) {
        return Some(nfb::extract(http, url).await);
    }
    if dfb::matches(url) {
        return Some(dfb::extract(http, url).await);
    }
    None
}
