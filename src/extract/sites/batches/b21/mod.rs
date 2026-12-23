//! Batch 21 of sites ported from yt-dlp: European public media and news. LRT (Lithuania), ERR (Estonia), APA,
//! TU Graz, CDA, iPrima / CNN Prima, Polskie Radio, Bergens Tidende (SVP), LSM (Latvia), Czech Radio, DVTV, Nova
//! Play, Elonet, Arnes Video, hessenschau, 3sat, Radio ZET, Wykop, RTL Nederland / RTL Luxembourg, DPG Media's
//! MyChannels (Medialaan), INA, NPO (with SchoolTV, Het Klokhuis, VPRO, WNL, Andere Tijden).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

use crate::extract::{Extracted, Http, Result};

mod apa;
mod arnes;
mod cda;
mod common;
mod dreisat;
mod dvtv;
mod elonet;
mod err;
mod hrfensehen;
mod ina;
mod iprima;
mod js;
mod lrt;
mod lsm;
mod medialaan;
mod novaplay;
mod npo;
mod polskieradio;
mod radiozet;
mod rozhlas;
mod rtlnl;
mod tubetugraz;
mod vgtv;
mod wykop;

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
    lrt, err, apa, tubetugraz, cda, iprima, polskieradio, vgtv, lsm, rozhlas, dvtv, novaplay, elonet, arnes, hrfensehen, dreisat,
    radiozet, wykop, rtlnl, medialaan, ina, npo,
);
