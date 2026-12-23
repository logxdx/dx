//! Batch 27 of sites ported from yt-dlp (Asia, Oceania and Latin America): VTV/VTVGo, Monster Siren, 9Now, 1News,
//! JTBC, Bigo, LiTV, Tele13, Sport5, RCTI+, Ku6, CTS News, Le, OnDemandKorea, Meipai, MBN, Xinpianchang, DAM★とも,
//! WhoWatch, El Trece TV, the Japanese Diet (Shugiin, Sangiin), ShemarooMe, FPT Play.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod bigo;
#[allow(dead_code)]
mod common;
mod ctsnews;
mod damtomo;
mod eltrecetv;
mod fptplay;
mod hypergryph;
mod japandiet;
mod jtbc;
mod ku6;
mod leeco;
mod litv;
mod mbn;
mod meipai;
mod ninenow;
mod ondemandkorea;
mod onenewsnz;
mod rcti;
mod shemaroome;
mod sport5;
mod tele13;
mod vtv;
mod whowatch;
mod xinpianchang;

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
    vtv, hypergryph, ninenow, onenewsnz, jtbc, litv, tele13, sport5, rcti, ku6, ctsnews, leeco, ondemandkorea, meipai, mbn,
    xinpianchang, damtomo, whowatch, eltrecetv, japandiet, shemaroome, fptplay,
    // Last: its `bigo.tv/<name>` pattern is the broadest.
    bigo,
);
