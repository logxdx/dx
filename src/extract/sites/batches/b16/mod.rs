//! Batch 16 of sites ported from yt-dlp: Eastern European, Russian, Balkan, Greek and Iranian media.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod agora;
mod antenna;
mod ceskatelevize;
mod firsttv;
mod matchtv;
mod n1;
mod nova;
mod ntvru;
mod rtvslo;
mod seznamzpravy;
mod smotrim;
mod telewebion;
mod tv24ua;
mod tvp;
mod videa;
mod yandexdisk;

macro_rules! sites {
    ($($m:ident),* $(,)?) => {
        pub fn claims(url: &str) -> bool {
            $($m::matches(url))||*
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
    firsttv, matchtv, rtvslo, smotrim, nova, seznamzpravy, videa, n1, tvp, tv24ua, agora, ceskatelevize, yandexdisk, antenna,
    telewebion,
    // Last: claims almost any ntv.ru page.
    ntvru,
);
