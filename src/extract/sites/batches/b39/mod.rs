//! Batch 39 of sites ported from yt-dlp (wave 8, unranked sites): @Scale conferences, Cam FM, Cozy.tv, Daystar,
//! FootyRoom, Glide, Historic Films, KommuneTV, Loco, Neko Hacker, OnDemandChina, peer.tv, PopcornTV, Rad,
//! Shiey, STACOMMU / THEATER COMPLEX TOWN, Tarang Plus, TrueID, Volej.TV, WimTV.
//!
//! To add a site: `mod site;` here, then add it to the `sites!` list.

use crate::extract::{Extracted, Http, Result};

mod atscaleconf;
mod camfm;
mod common;
mod cozytv;
mod daystar;
mod footyroom;
mod glide;
mod historicfilms;
mod kommunetv;
mod loco;
mod nekohacker;
mod odkmedia;
mod peertv;
mod popcorntv;
mod radlive;
mod shiey;
mod stacommu;
mod tarangplus;
mod trueid;
mod volejtv;
mod wimtv;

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
    atscaleconf, camfm, cozytv, daystar, footyroom, glide, historicfilms, kommunetv, loco, nekohacker, odkmedia, peertv,
    popcorntv, radlive, shiey, stacommu, tarangplus, trueid, volejtv, wimtv,
);
