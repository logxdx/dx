//! Batch 05 of sites ported from yt-dlp: Business Insider, NPR, Blogger, Caltrans, Condé Nast, SlideShare, Library of
//! Congress, USA TODAY, El País, SPIEGEL, European Parliament webstreams, MSN, UN Web TV, The Weather Channel, MIT
//! (OCW, TechTV), Wikimedia Commons.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

use crate::extract::{Extracted, Http, Result};

mod blogger;
mod businessinsider;
mod caltrans;
mod common;
mod condenast;
mod elpais;
mod europa;
mod libraryofcongress;
mod mit;
mod msn;
mod npr;
mod slideshare;
mod spiegel;
mod theweatherchannel;
mod unitednations;
mod usatoday;
mod wikimedia;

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
    businessinsider, npr, blogger, caltrans, condenast, slideshare, libraryofcongress, usatoday, elpais, spiegel, europa, msn,
    unitednations, theweatherchannel, mit, wikimedia,
);
