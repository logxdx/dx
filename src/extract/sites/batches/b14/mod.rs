//! Batch 14 of sites ported from yt-dlp: RT (news, documentaries, Ruptly), Sky Italia (Sky TG24, TV8, Cielo, Sky
//! Arte), GEDI's newspaper videos, Mediaset Infinity, TF1, AlloCiné, Radio France, RFI Français facile, RTÉ,
//! Formula 1 and Red Bull TV.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod allocine;
mod formula1;
mod francaisfacile;
mod gedidigital;
mod mediaset;
mod radiofrance;
mod redbulltv;
mod rte;
mod rtnews;
mod skyit;
mod tf1;

pub fn claims(url: &str) -> bool {
    rtnews::matches(url)
        || skyit::matches(url)
        || gedidigital::matches(url)
        || mediaset::matches(url)
        || tf1::matches(url)
        || allocine::matches(url)
        || radiofrance::matches(url)
        || francaisfacile::matches(url)
        || rte::matches(url)
        || formula1::matches(url)
        || redbulltv::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if rtnews::matches(url) {
        return Some(rtnews::extract(http, url).await);
    }
    if skyit::matches(url) {
        return Some(skyit::extract(http, url).await);
    }
    if gedidigital::matches(url) {
        return Some(gedidigital::extract(http, url).await);
    }
    if mediaset::matches(url) {
        return Some(mediaset::extract(http, url).await);
    }
    if tf1::matches(url) {
        return Some(tf1::extract(http, url).await);
    }
    if allocine::matches(url) {
        return Some(allocine::extract(http, url).await);
    }
    if radiofrance::matches(url) {
        return Some(radiofrance::extract(http, url).await);
    }
    if francaisfacile::matches(url) {
        return Some(francaisfacile::extract(http, url).await);
    }
    if rte::matches(url) {
        return Some(rte::extract(http, url).await);
    }
    if formula1::matches(url) {
        return Some(formula1::extract(http, url).await);
    }
    if redbulltv::matches(url) {
        return Some(redbulltv::extract(http, url).await);
    }
    None
}
