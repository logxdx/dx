//! Batch 16 of sites ported from yt-dlp: Eastern European, Russian, Balkan, Greek and Iranian media.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod firsttv;
mod matchtv;
mod n1;
mod nova;
mod rtvslo;
mod seznamzpravy;
mod smotrim;
mod videa;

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

sites!(firsttv, matchtv, rtvslo, smotrim, nova, seznamzpravy, videa, n1);
