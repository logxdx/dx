//! Batch 34 of sites ported from yt-dlp (long tail): ZAIKO, bTV Plus, ScreenRec, the TV 2 regional stations, PandaTV,
//! webcamera.pl, piapro, The HighWire, ASOBISTAGE, CPAC, MyVideo.ge, ownCloud (sciebo), Newsy, funk (nexx), Faulio
//! (Aloula, Bahry, Maraya, SAT-7 PLUS), CamModels, MagellanTV, Digiview, GameDev.tv, Niconico Channel Plus,
//! XXXYMovies, MagentaMusik, Murrtube, NonkTube, AGalega, Erocast, TV5 Unis, PokerGO and Stream.cz.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

use crate::extract::{Extracted, Http, Result};

mod btvplus;
mod cammodels;
mod common;
mod cpac;
mod digiview;
mod erocast;
mod murrtube;
mod myvideoge;
mod newsy;
mod nonktube;
mod owncloud;
mod pandatv;
mod piapro;
mod screenrec;
mod thehighwire;
mod webcamerapl;
mod xxxymovies;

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
    btvplus, screenrec, pandatv, webcamerapl, piapro, thehighwire, cpac, myvideoge, owncloud, newsy, cammodels, digiview,
    xxxymovies, murrtube, nonktube, erocast,
);
