//! Batch 35 of sites ported from yt-dlp: Scripps Networks (Food Network family, via ThePlatform), KukuluLive, Tvigle,
//! FilmOn, OnePlace, Viidea (VideoLectures.NET), Télé-Québec, Beacon, Cybrary, Free Speech TV, Tele 5, VidLii, MIXCH,
//! Netzkino, ViewLift, 2M, Canal+, nexx, ULIZA, AZ Medien, Vid.ly, MediaWorks NZ, Premiership Rugby, RTVC Play,
//! TRT Çocuk, FreeTV, CJSW, Popcorntimes and EUscreen.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod azmedien;
mod beacon;
mod canalplus;
mod cjsw;
mod common;
mod cybrary;
mod deuxm;
mod euscreen;
mod filmon;
mod freespeech;
mod freetv;
mod js;
mod kukululive;
mod mediaworksnz;
mod mixch;
mod netzkino;
mod nexx;
mod oneplace;
mod popcorntimes;
mod premiershiprugby;
mod rtvcplay;
mod scrippsnetworks;
mod tele5;
mod telequebec;
mod trtcocuk;
mod tvigle;
mod uliza;
mod viewlift;
mod vidlii;
mod vidly;
mod viidea;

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
    scrippsnetworks,
    kukululive,
    tvigle,
    filmon,
    oneplace,
    viidea,
    beacon,
    cybrary,
    freespeech,
    tele5,
    vidlii,
    mixch,
    netzkino,
    viewlift,
    deuxm,
    canalplus,
    nexx,
    uliza,
    azmedien,
    vidly,
    mediaworksnz,
    premiershiprugby,
    rtvcplay,
    trtcocuk,
    freetv,
    cjsw,
    popcorntimes,
    euscreen,
    telequebec,
);
