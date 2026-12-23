//! Batch 32 of sites ported from yt-dlp: subscription and TV services (10play, ADN, HIDIVE, ICI TOU.TV, Hungama,
//! Cineverse, Duoplay, Islam Channel, Learning on Screen, Brilliant Pala), live platforms (OPENREC/mellow-fan, DLive,
//! Mirrativ, Huajiao, Z-aN, Roya TV), video and music sites (OFTV, BoxCast, StreetVoice, mx3, Yappy, Locipo,
//! Funker530, Rokfin, Slutload, Audi MediaTV) and Brightcove pages (NOW, DrTalks, Māori Television).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod adn;
mod audimedia;
mod boxcast;
mod brilliantpala;
mod cineverse;
mod common;
mod dlive;
mod drtalks;
mod duoplay;
mod funker530;
mod hidive;
mod huajiao;
mod hungama;
mod islamchannel;
mod learningonscreen;
mod locipo;
mod maoritv;
mod mirrativ;
mod mx3;
mod nowcanal;
mod oftv;
mod openrec;
mod rokfin;
mod roya;
mod slutload;
mod streetvoice;
mod tenplay;
mod toutv;
mod yappy;
mod zan;

macro_rules! sites {
    ($($m:ident),* $(,)?) => {
        pub fn claims(url: &str) -> bool {
            false $(|| $m::matches(url))*
        }

        pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
            $(
                if $m::matches(url) {
                    return Some($m::extract(http, url).await);
                }
            )*
            None
        }
    };
}

sites!(
    adn, audimedia, boxcast, brilliantpala, cineverse, dlive, drtalks, duoplay, funker530, hidive, huajiao, hungama, islamchannel, learningonscreen, locipo,
    maoritv, mirrativ, mx3, nowcanal, oftv, openrec, rokfin, roya, slutload, streetvoice, tenplay, toutv, yappy, zan
);
