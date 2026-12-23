//! Batch 18 of sites ported from yt-dlp: podcasts (Megaphone, Simplecast, iVoox, Omny.fm), audio (Beatport),
//! creators and social (Boosty, Likee, Truth Social, LBRY/Odysee lists, Game Jolt, GoPro), news (The Epoch Times,
//! The Intercept, Democracy Now!) and live cams (CamSoda, BongaCams).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod beatport;
mod bongacams;
mod boosty;
mod camsoda;
mod common;
mod democracynow;
mod epoch;
mod gamejolt;
mod gopro;
mod ivoox;
mod lbry;
mod likee;
mod megaphone;
mod omnyfm;
mod simplecast;
mod theintercept;
mod truth;

pub fn claims(url: &str) -> bool {
    megaphone::matches(url)
        || simplecast::matches(url)
        || ivoox::matches(url)
        || omnyfm::matches(url)
        || beatport::matches(url)
        || boosty::matches(url)
        || likee::matches(url)
        || truth::matches(url)
        || lbry::matches(url)
        || gamejolt::matches(url)
        || epoch::matches(url)
        || theintercept::matches(url)
        || democracynow::matches(url)
        || gopro::matches(url)
        || camsoda::matches(url)
        || bongacams::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if megaphone::matches(url) {
        return Some(megaphone::extract(http, url).await);
    }
    if simplecast::matches(url) {
        return Some(simplecast::extract(http, url).await);
    }
    if ivoox::matches(url) {
        return Some(ivoox::extract(http, url).await);
    }
    if omnyfm::matches(url) {
        return Some(omnyfm::extract(http, url).await);
    }
    if beatport::matches(url) {
        return Some(beatport::extract(http, url).await);
    }
    if boosty::matches(url) {
        return Some(boosty::extract(http, url).await);
    }
    if likee::matches(url) {
        return Some(likee::extract(http, url).await);
    }
    if truth::matches(url) {
        return Some(truth::extract(http, url).await);
    }
    if lbry::matches(url) {
        return Some(lbry::extract(http, url).await);
    }
    if gamejolt::matches(url) {
        return Some(gamejolt::extract(http, url).await);
    }
    if epoch::matches(url) {
        return Some(epoch::extract(http, url).await);
    }
    if theintercept::matches(url) {
        return Some(theintercept::extract(http, url).await);
    }
    if democracynow::matches(url) {
        return Some(democracynow::extract(http, url).await);
    }
    if gopro::matches(url) {
        return Some(gopro::extract(http, url).await);
    }
    if camsoda::matches(url) {
        return Some(camsoda::extract(http, url).await);
    }
    if bongacams::matches(url) {
        return Some(bongacams::extract(http, url).await);
    }
    None
}
