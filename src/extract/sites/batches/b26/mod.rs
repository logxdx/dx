//! Batch 26 of sites ported from yt-dlp: European public media, news and culture — HRTi, RÚV, TV4, MediaKlikk,
//! OPEN TV/ethnos, VTM, Indavideo, ServusTV, JOJ, ERT/ERTFLIX, Lumni, Radio Radicale, Vbox7, Dumpert, Philharmonie de
//! Paris, LA7 Play, TV2 Play, Studyflix, Bibel TV, Mojevideo, LNK, S4C, KiKA, STVR (RTVS).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

use crate::extract::{Extracted, Http, Result};

mod bibeltv;
mod common;
mod dumpert;
mod ertgr;
mod hrti;
mod indavideo;
mod joj;
mod kika;
mod la7;
mod lnk;
mod lumni;
mod mediaklikk;
mod mojevideo;
mod philharmoniedeparis;
mod radioradicale;
mod rtvs;
mod ruv;
mod s4c;
mod servus;
mod studyflix;
mod tv2hu;
mod tv4;
mod tvopengr;
mod vbox7;
mod vtm;

/// Each site's `matches` and `extract`, in the order they are tried.
macro_rules! sites {
    ($($m:ident),* $(,)?) => {
        pub fn claims(url: &str) -> bool {
            false $(|| $m::matches(url))*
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
    hrti, ruv, tv4, mediaklikk, tvopengr, vtm, indavideo, servus, joj, ertgr, lumni, radioradicale, vbox7, dumpert,
    philharmoniedeparis, la7, tv2hu, studyflix, bibeltv, mojevideo, lnk, s4c, kika, rtvs,
);
