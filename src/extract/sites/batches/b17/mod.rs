//! Batch 17 of sites ported from yt-dlp: Asia, Oceania, Latin America and Iberia (CGTN, JioSaavn, SonyLIV, Abema,
//! Kenh14, CCTV, MX Player, TVer, SBS, BioBioChile, Telecinco, 3Cat, RTP, TVI Player, Zing MP3).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod common;
mod streaks;
mod abematv;
mod biobiochiletv;
mod ccma;
mod cctv;
mod cgtn;
mod jiosaavn;
mod kenh14;
mod mxplayer;
mod rtp;
mod sbs;
mod sonyliv;
mod telecinco;
mod tver;
mod tviplayer;
mod zingmp3;

pub fn claims(url: &str) -> bool {
    cgtn::matches(url)
        || biobiochiletv::matches(url)
        || tviplayer::matches(url)
        || kenh14::matches(url)
        || cctv::matches(url)
        || telecinco::matches(url)
        || ccma::matches(url)
        || rtp::matches(url)
        || sbs::matches(url)
        || jiosaavn::matches(url)
        || mxplayer::matches(url)
        || sonyliv::matches(url)
        || abematv::matches(url)
        || tver::matches(url)
        || zingmp3::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if cgtn::matches(url) {
        return Some(cgtn::extract(http, url).await);
    }
    if biobiochiletv::matches(url) {
        return Some(biobiochiletv::extract(http, url).await);
    }
    if tviplayer::matches(url) {
        return Some(tviplayer::extract(http, url).await);
    }
    if kenh14::matches(url) {
        return Some(kenh14::extract(http, url).await);
    }
    if cctv::matches(url) {
        return Some(cctv::extract(http, url).await);
    }
    if telecinco::matches(url) {
        return Some(telecinco::extract(http, url).await);
    }
    if ccma::matches(url) {
        return Some(ccma::extract(http, url).await);
    }
    if rtp::matches(url) {
        return Some(rtp::extract(http, url).await);
    }
    if sbs::matches(url) {
        return Some(sbs::extract(http, url).await);
    }
    if jiosaavn::matches(url) {
        return Some(jiosaavn::extract(http, url).await);
    }
    if mxplayer::matches(url) {
        return Some(mxplayer::extract(http, url).await);
    }
    if sonyliv::matches(url) {
        return Some(sonyliv::extract(http, url).await);
    }
    if abematv::matches(url) {
        return Some(abematv::extract(http, url).await);
    }
    if tver::matches(url) {
        return Some(tver::extract(http, url).await);
    }
    if zingmp3::matches(url) {
        return Some(zingmp3::extract(http, url).await);
    }
    None
}
