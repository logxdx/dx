//! Batch 07 of sites ported from yt-dlp: European news sites. Le Monde, Bild, RCS (Corriere della Sera, Gazzetta, ...),
//! Onet, n-tv, BFMTV, kicker, Dagbladet TV, Iltalehti, SAPO Vídeos, Le Figaro, Expressen, heise, Sky (News, Sports),
//! The Sun, The Mirror.
//!
//! To add a site: `mod site;` here, then list it in `sites!` below.

use crate::extract::{Extracted, Http, Result};

mod bfmtv;
mod bild;
mod common;
mod dbtv;
mod expressen;
mod heise;
mod iltalehti;
mod kicker;
mod lefigaro;
mod lemonde;
mod mirrorcouk;
mod ntvde;
mod onet;
mod rcs;
mod sapo;
mod sky;
mod thesun;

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

sites!(lemonde, bild, rcs, onet, ntvde, bfmtv, kicker, dbtv, iltalehti, sapo, lefigaro, expressen, heise, sky, thesun, mirrorcouk);
