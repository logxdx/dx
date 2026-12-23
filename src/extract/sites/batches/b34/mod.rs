//! Batch 34 of sites ported from yt-dlp (long tail): ZAIKO, bTV Plus, ScreenRec, the TV 2 regional stations, PandaTV,
//! webcamera.pl, piapro, The HighWire, ASOBISTAGE, CPAC, MyVideo.ge, ownCloud (sciebo), Newsy, funk (nexx), Faulio
//! (Aloula, Bahry, Maraya, SAT-7 PLUS), CamModels, MagellanTV, Digiview, GameDev.tv, Niconico Channel Plus,
//! XXXYMovies, MagentaMusik, Murrtube, NonkTube, AGalega, Erocast, TV5 Unis, PokerGO and Stream.cz.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

use crate::extract::{Extracted, Http, Result};

mod agalega;
mod asobistage;
mod btvplus;
mod cammodels;
mod common;
mod cpac;
mod digiview;
mod erocast;
mod faulio;
mod funk;
mod gamedevtv;
mod magellantv;
mod magentamusik;
mod murrtube;
mod myvideoge;
mod newsy;
mod niconicochannelplus;
mod nonktube;
mod owncloud;
mod pandatv;
mod piapro;
mod pokergo;
mod screenrec;
mod streamcz;
mod thehighwire;
mod tv2dk;
mod tv5unis;
mod webcamerapl;
mod xxxymovies;
mod zaiko;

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
    zaiko, btvplus, screenrec, tv2dk, pandatv, webcamerapl, piapro, thehighwire, asobistage, cpac, myvideoge, owncloud, newsy,
    funk, faulio, cammodels, magellantv, digiview, gamedevtv, niconicochannelplus, xxxymovies, murrtube, nonktube, agalega,
    erocast, tv5unis, pokergo, streamcz,
    // Last: claims any magentamusik.de/<slug> page, as yt-dlp does.
    magentamusik,
);
