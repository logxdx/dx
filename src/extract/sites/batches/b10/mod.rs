//! Batch 10 of sites ported from yt-dlp: Discogs, Myspace, Kickstarter, Nintendo Direct, Udemy, Khan Academy, Last.fm,
//! media.ccc.de, Olympics.com, FIFA+, MLB.com and Rumble.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

use crate::extract::{Extracted, Http, Result};

mod ccc;
mod common;
mod discogs;
mod fifa;
mod khanacademy;
mod kickstarter;
mod lastfm;
mod mlb;
mod myspace;
mod nintendo;
mod olympics;
mod rumble;
mod udemy;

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

sites!(discogs, myspace, kickstarter, nintendo, udemy, khanacademy, lastfm, ccc, olympics, fifa, mlb, rumble);
