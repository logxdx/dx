//! Batch 28 of sites ported from yt-dlp: US, UK and Canadian TV, sport, music and culture. STAR TREK, FOX 9 (Anvato),
//! BET and VH1 (on a copy of batch 23's MTV Networks code), Vevo, the DP World Tour, Dropout (Vimeo OTT), Crooks and
//! Liars, Tennis TV, TBS/TNT/truTV (Turner NGTV), USA Network (batch 04's ThePlatform), Team Coco, The Chosen,
//! Charlie Rose, CuriosityStream, TVO, the Berliner Philharmoniker's Digital Concert Hall, IDAGIO, Universal Music
//! Deutschland, Parliament Live (Red Bee Media), NOWNESS, Perform Group's ePlayer and WorldStarHipHop.
//! Brightcove-hosted sites hand their videos to dx's Brightcove extractor.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod anvato;
mod bet;
mod charlierose;
mod common;
mod crooksandliars;
mod curiositystream;
mod digitalconcerthall;
mod dropout;
mod europeantour;
mod fox9;
mod idagio;
mod mtvservices;
mod nowness;
mod performgroup;
mod redbee;
mod startrek;
mod tbs;
mod teamcoco;
mod tennistv;
mod thechosen;
mod tvo;
mod umg;
mod usanetwork;
mod vevo;
mod vh1;
mod worldstarhiphop;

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
    startrek,
    fox9,
    bet,
    vevo,
    vh1,
    europeantour,
    dropout,
    crooksandliars,
    tennistv,
    tbs,
    usanetwork,
    teamcoco,
    thechosen,
    charlierose,
    curiositystream,
    tvo,
    digitalconcerthall,
    idagio,
    umg,
    redbee,
    nowness,
    performgroup,
    worldstarhiphop,
);
