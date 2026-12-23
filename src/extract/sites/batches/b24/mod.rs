//! Batch 24 of sites ported from yt-dlp: podcasts (Player FM, ART19, Listen Notes, Podchaser, Subsplash, This American
//! Life, Soundgasm), social networks (Gab, GETTR, Minds), creator and business video platforms (Allstar, Epidemic
//! Sound, Clipchamp, Fathom, GoTo Stage, Screencast, Bitmovin, MainStreaming, Glomex, Webcaster, Veo, Angel, Gaia).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod allstar;
mod angel;
mod art19;
mod bitmovin;
mod clipchamp;
mod common;
mod epidemicsound;
mod fathom;
mod gab;
mod gaia;
mod gettr;
mod glomex;
mod gotostage;
mod listennotes;
mod mainstreaming;
mod minds;
mod playerfm;
mod podchaser;
mod screencast;
mod soundgasm;
mod subsplash;
mod thisamericanlife;
mod veo;
mod webcaster;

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
    playerfm, art19, listennotes, podchaser, subsplash, thisamericanlife, soundgasm, gab, gettr, minds, allstar, epidemicsound,
    clipchamp, fathom, gotostage, screencast, bitmovin, mainstreaming, glomex, webcaster, veo, angel, gaia
);
