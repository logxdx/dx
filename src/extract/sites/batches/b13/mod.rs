//! Batch 13 of sites ported from yt-dlp: Daum tvpot, Toutiao, KinoPoisk, Nate TV, Xigua, Ximalaya, Kompas, Mango TV,
//! Hotstar, UDN, NTV (cu.ntv.co.jp), TwitCasting, SOOP (AfreecaTV) live/user/catch story, NZ Herald, The Star.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod afreecatv;
mod common;
mod daum;
mod hotstar;
mod ixigua;
mod kinopoisk;
mod kompas;
mod mgtv;
mod nate;
mod ntvcojp;
mod nzherald;
mod thestar;
mod toutiao;
mod twitcasting;
mod udn;
mod ximalaya;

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

sites!(daum, toutiao, kinopoisk, nate, ixigua, ximalaya, kompas, mgtv, hotstar, udn, ntvcojp, twitcasting, afreecatv, nzherald, thestar);
