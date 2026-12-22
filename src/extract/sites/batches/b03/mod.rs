//! Batch 03 of sites ported from yt-dlp: Chinese and Russian music services (QQ Music, NetEase, Yandex Music), Tencent
//! Video / WeTV / iflix, shopping sites (Alibaba, AliExpress, Amazon, Amazon miniTV, eBay), IMDb, meeting recordings
//! (Zoom, Webex), Cisco Live, Microsoft's players and Adobe TV.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod common;

mod adobetv;
mod alibaba;
mod aliexpress;
mod amazon;
mod amazonminitv;
mod ciscolive;
mod ciscowebex;
mod ebay;
mod imdb;
mod microsoftembed;
mod neteasemusic;
mod qqmusic;
mod tencent;
mod yandexmusic;
mod zoom;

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

// amazonminitv before amazon: both are on amazon.in.
sites!(
    qqmusic, tencent, yandexmusic, neteasemusic, alibaba, aliexpress, amazonminitv, amazon, ebay, imdb, zoom, ciscowebex, ciscolive,
    microsoftembed, adobetv,
);
