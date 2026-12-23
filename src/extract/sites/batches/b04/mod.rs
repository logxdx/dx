//! Batch 04 of sites ported from yt-dlp: ESPN (clips, articles, WatchESPN, ESPNcricinfo, FiveThirtyEight), the Wall
//! Street Journal, Globo, UOL and NBCUniversal's sites (NBC, Bravo, Oxygen, SYFY, NBC Olympics, NBC and Telemundo
//! stations), with the small part of ThePlatform they need.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod espn;
mod globo;
mod nbc;
pub(crate) mod theplatform;
mod uol;
mod wsj;

pub fn claims(url: &str) -> bool {
    espn::matches(url) || wsj::matches(url) || globo::matches(url) || uol::matches(url) || nbc::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if espn::matches(url) {
        return Some(espn::extract(http, url).await);
    }
    if wsj::matches(url) {
        return Some(wsj::extract(http, url).await);
    }
    if globo::matches(url) {
        return Some(globo::extract(http, url).await);
    }
    if uol::matches(url) {
        return Some(uol::extract(http, url).await);
    }
    if nbc::matches(url) {
        return Some(nbc::extract(http, url).await);
    }
    None
}
