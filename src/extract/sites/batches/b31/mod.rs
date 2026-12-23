//! Batch 31 of sites ported from yt-dlp: long-tail sites. Sports and TV (SportEurope.TV, 7plus, meWATCH/Toggle, BX1,
//! PLAY/GoPlay, Corus, TVW, Canal Alpha, MySpass, Mocha), courses (Academic Earth, Kodeco/raywenderlich, Frontend
//! Masters, Lecturio, PyVideo, Web of Stories), music (Clyp, Eggs, Q-dance, STAGE+, Graspop) and more (Chilloutzone,
//! HITRECORD, Filmweb, altCensored, LoveHomePorn, Cineteca Milano, EPIC ON, Zapiks).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod academicearth;
mod altcensored;
mod canalalpha;
mod chilloutzone;
mod cinetecamilano;
mod clyp;
mod common;
mod corus;
mod eggs;
mod epicon;
mod filmweb;
mod frontendmasters;
mod goplay;
mod graspop;
mod hitrecord;
mod lecturio;
mod lovehomeporn;
mod mocha;
mod myspass;
mod pyvideo;
mod qdance;
mod raywenderlich;
mod sevenplus;
mod sportdeutschland;
mod stageplus;
mod telebruxelles;
mod toggle;
mod tvw;
mod webofstories;
mod zapiks;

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
    sportdeutschland, sevenplus, clyp, toggle, academicearth, raywenderlich, telebruxelles, goplay, frontendmasters, chilloutzone, lecturio,
    hitrecord, filmweb, graspop, qdance, corus, altcensored, stageplus, tvw, mocha, pyvideo, lovehomeporn, myspass, eggs, cinetecamilano,
    webofstories, epicon, zapiks, canalalpha,
);
