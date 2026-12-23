//! Batch 33 of sites ported from yt-dlp, long-tail sites: Mangomolo, Paramount Press Express, rudo.video, Vidflex,
//! Skeb, ToonGoggles, egghead.io, ASOBI CHANNEL, Palco MP3, Whyp, TVA+, CRTVG, NZ On Screen, Banned.Video, Culture
//! Unplugged, uStudio, Canal 1, 3Speak, CrowdBunker, Noice, SPWN, TV Noe, Massengeschmack TV, FILMARCHIV ON, Play
//! Suisse, BanBye, Piksel and RTRFM.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod asobichannel;
mod banbye;
mod bannedvideo;
mod canal1;
mod cbs;
mod common;
mod crowdbunker;
mod crtvg;
mod cultureunplugged;
mod egghead;
mod filmarchiv;
mod mangomolo;
mod massengeschmacktv;
mod noice;
mod nzonscreen;
mod palcomp3;
mod piksel;
mod playsuisse;
mod rtrfm;
mod rudovideo;
mod skeb;
mod spwn;
mod threespeak;
mod toongoggles;
mod tva;
mod tvnoe;
mod ustudio;
mod vidflex;
mod whyp;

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
    mangomolo, cbs, rudovideo, vidflex, skeb, toongoggles, egghead, asobichannel, palcomp3, whyp, tva, crtvg, nzonscreen, bannedvideo,
    cultureunplugged, ustudio, canal1, threespeak, crowdbunker, noice, spwn, tvnoe, massengeschmacktv, filmarchiv, playsuisse, banbye,
    piksel, rtrfm,
);
