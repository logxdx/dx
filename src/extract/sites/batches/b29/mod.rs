//! Batch 29 of sites ported from yt-dlp: video platforms (Scrolller, Screencastify, Screencast-O-Matic, Zype, 3Q SDN,
//! STREAKS, Parler, Cellebrite), education (Treehouse, Mediasite, Platzi, Blackboard Collaborate, Craftsy), podcasts
//! and audio (PRX, Podbay, Mave, Vocaroo, SampleFocus, Blerp), live radio and streams (Mixlr, NTS, YouNow), Hytale
//! news, and the href.li redirect.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod blackboardcollaborate;
mod blerp;
mod cellebrite;
mod common;
mod craftsy;
mod hrefli;
mod hytale;
mod mave;
mod mediasite;
mod mixlr;
mod nts;
mod parler;
mod platzi;
mod podbayfm;
mod prx;
mod samplefocus;
mod screencastify;
mod screencastomatic;
mod scrolller;
mod streaks;
mod teamtreehouse;
mod threeqsdn;
mod vocaroo;
mod younow;
mod zype;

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
    hrefli, scrolller, vocaroo, screencastify, zype, threeqsdn, teamtreehouse, screencastomatic, prx, mediasite, hytale, platzi,
    podbayfm, mixlr, nts, mave, blackboardcollaborate, streaks, parler, younow, samplefocus, blerp, craftsy, cellebrite
);
