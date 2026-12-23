//! Batch 37 of sites ported from yt-dlp (wave 8, unranked sites): Aitube.kz, Audiodraft, Canal C2, croatian.film,
//! ETTU TV, Fuyin TV, GodResource, Icareus Suite portals, La Xarxa Més, MATCHi TV, Nina Protocol, Outside TV,
//! PIA LIVE STREAM, PrankCast, Ride Home, Soft White Underbelly, StoryFire, Teachable, VideoKen, VR SQUARE,
//! Yorkshire Film Archive.
//!
//! To add a site: `mod site;` here, then add it to the `sites!` list.

use crate::extract::{Extracted, Http, Result};

mod aitube;
mod audiodraft;
mod canalc2;
mod common;
mod croatianfilm;
mod ettutv;
mod fuyintv;
mod godresource;
mod icareus;
mod laxarxames;
mod matchitv;
mod ninaprotocol;
mod outsidetv;
mod pialive;
mod prankcast;
mod ridehome;
mod softwhiteunderbelly;
mod storyfire;
mod teachable;
mod videoken;
mod vrsquare;
mod yfanefa;

macro_rules! sites {
    ($($site:ident),+ $(,)?) => {
        pub fn claims(url: &str) -> bool {
            false $( || $site::matches(url) )+
        }

        pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
            $( if $site::matches(url) { return Some($site::extract(http, url).await); } )+
            None
        }
    };
}

sites!(
    aitube, audiodraft, canalc2, croatianfilm, ettutv, fuyintv, godresource, icareus, laxarxames, matchitv, ninaprotocol,
    outsidetv, pialive, prankcast, ridehome, softwhiteunderbelly, storyfire, teachable, videoken, vrsquare, yfanefa,
);
