//! Batch 25 of sites ported from yt-dlp: adult, education and misc — Iwara, ManyVids, MyVidster, DrTuber, the Txxx
//! family and PornTop, eBaum's World, Moviepilot, Packt, JoVE, BrainPOP, TV5MONDE, Vísir, Life.ru, MEGA TV, Star TV,
//! 5-tv.ru, Internazionale, Pinkbike and FC Zenit.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod brainpop;
mod common;
mod drtuber;
mod ebaumsworld;
mod fczenit;
mod fivetv;
mod internazionale;
mod iwara;
mod jove;
mod lifenews;
mod manyvids;
mod megatvcom;
mod moviepilot;
mod myvidster;
mod packtpub;
mod pinkbike;
mod startv;
mod tv5mondeplus;
mod txxx;
mod visir;

pub fn claims(url: &str) -> bool {
    iwara::matches(url)
        || manyvids::matches(url)
        || myvidster::matches(url)
        || drtuber::matches(url)
        || txxx::matches(url)
        || ebaumsworld::matches(url)
        || moviepilot::matches(url)
        || packtpub::matches(url)
        || jove::matches(url)
        || brainpop::matches(url)
        || tv5mondeplus::matches(url)
        || visir::matches(url)
        || lifenews::matches(url)
        || megatvcom::matches(url)
        || startv::matches(url)
        || fivetv::matches(url)
        || internazionale::matches(url)
        || pinkbike::matches(url)
        || fczenit::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if iwara::matches(url) {
        return Some(iwara::extract(http, url).await);
    }
    if manyvids::matches(url) {
        return Some(manyvids::extract(http, url).await);
    }
    if myvidster::matches(url) {
        return Some(myvidster::extract(http, url).await);
    }
    if drtuber::matches(url) {
        return Some(drtuber::extract(http, url).await);
    }
    if txxx::matches(url) {
        return Some(txxx::extract(http, url).await);
    }
    if ebaumsworld::matches(url) {
        return Some(ebaumsworld::extract(http, url).await);
    }
    if moviepilot::matches(url) {
        return Some(moviepilot::extract(http, url).await);
    }
    if packtpub::matches(url) {
        return Some(packtpub::extract(http, url).await);
    }
    if jove::matches(url) {
        return Some(jove::extract(http, url).await);
    }
    if brainpop::matches(url) {
        return Some(brainpop::extract(http, url).await);
    }
    if tv5mondeplus::matches(url) {
        return Some(tv5mondeplus::extract(http, url).await);
    }
    if visir::matches(url) {
        return Some(visir::extract(http, url).await);
    }
    if lifenews::matches(url) {
        return Some(lifenews::extract(http, url).await);
    }
    if megatvcom::matches(url) {
        return Some(megatvcom::extract(http, url).await);
    }
    if startv::matches(url) {
        return Some(startv::extract(http, url).await);
    }
    if fivetv::matches(url) {
        return Some(fivetv::extract(http, url).await);
    }
    if internazionale::matches(url) {
        return Some(internazionale::extract(http, url).await);
    }
    if pinkbike::matches(url) {
        return Some(pinkbike::extract(http, url).await);
    }
    if fczenit::matches(url) {
        return Some(fczenit::extract(http, url).await);
    }
    None
}
