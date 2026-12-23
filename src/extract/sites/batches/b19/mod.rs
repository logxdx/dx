//! Batch 19 of sites ported from yt-dlp: education and enterprise video platforms and tech sites: KTH Play, ViMP
//! (Videocampus Sachsen and the other hosted instances), Opencast instances, InfoQ, Embedly cards, ON24, NetApp TV,
//! GetCourse, Pluralsight, Alura, Unistra UTV, Aeon, Ivideon, Tweakers, EroProfile, PeekVids/PlayVids.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

use crate::extract::{Extracted, Http, Result};

mod aeonco;
mod alura;
mod common;
mod embedly;
mod eroprofile;
mod getcourseru;
mod infoq;
mod ivideon;
mod kth;
mod netapp;
mod on24;
mod opencast;
mod peekvids;
mod pluralsight;
mod tweakers;
mod unistra;
mod videocampus_sachsen;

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

sites!(
    kth, videocampus_sachsen, opencast, infoq, embedly, on24, netapp, getcourseru, pluralsight, alura, unistra, aeonco, ivideon,
    tweakers, eroprofile, peekvids,
);
