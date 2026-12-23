//! Batch 30 of sites ported from yt-dlp: adult tubes (Nuvid, AlphaPorno, the FourTube family, Pornbox, SunPorno,
//! PornFlip, HellPorno, Nubiles-Porn), video platforms (WAT, Digiteka, Atresplayer, Mir 24, TVC, pr0gramm, GoodGame,
//! SlidesLive, Moving Image Archive, Amara, Screen9, O'Reilly/Safari, Sky News AU, NRL, puhutv, QingTing).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod alphaporno;
mod amara;
mod atresplayer;
mod common;
mod digiteka;
mod fourtube;
mod goodgame;
mod hellporno;
mod mir24tv;
mod movingimage;
mod nrl;
mod nubilesporn;
mod nuvid;
mod pornbox;
mod pornflip;
mod pr0gramm;
mod puhutv;
mod qingting;
mod safari;
mod screen9;
mod skynewsau;
mod slideslive;
mod sunporno;
mod tvc;
mod wat;

macro_rules! sites {
    ($($m:ident),* $(,)?) => {
        pub fn claims(url: &str) -> bool {
            $($m::matches(url))||*
        }

        pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
            $(if $m::matches(url) {
                return Some($m::extract(http, url).await);
            })*
            None
        }
    };
}

sites!(
    nuvid, alphaporno, fourtube, pornbox, sunporno, pornflip, hellporno, nubilesporn, wat, digiteka, atresplayer, mir24tv, tvc, pr0gramm,
    goodgame, slideslive, movingimage, amara, screen9, safari, skynewsau, nrl, puhutv, qingting,
);
