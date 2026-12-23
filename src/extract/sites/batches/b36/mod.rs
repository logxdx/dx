//! Batch 36 of sites ported from yt-dlp, long-tail sites: Rooster Teeth, Masters, Hype Machine, phoenix, medici.tv,
//! Global Player, UR Play, ZenPorn, Holodex, SR Mediathek, TOGGO, GronkhTV, 17LIVE, Floatplane, onsen, Pear Video,
//! PornoTube, XboxClips, Rinse FM, WRESTLE UNIVERSE, Canal Sur Más, SEN, TruNews, Gaskrank, Monstercat, Zetland,
//! TwentyThree, dctp.tv.
//!
//! To add a site: `mod site;` here, then add it to the `sites!` list.

use crate::extract::{Extracted, Http, Result};

mod canalsurmas;
mod common;
mod dctp;
mod floatplane;
mod gaskrank;
mod globalplayer;
mod gronkh;
mod holodex;
mod hypem;
mod ichinanalive;
mod masters;
mod medici;
mod monstercat;
mod onsen;
mod pearvideo;
mod phoenix;
mod pornotube;
mod rinsefm;
mod roosterteeth;
mod sen;
mod srmediathek;
mod toggo;
mod trunews;
mod twentythreevideo;
mod urplay;
mod wrestleuniverse;
mod xboxclips;
mod zenporn;
mod zetland;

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
    roosterteeth, masters, hypem, phoenix, medici, globalplayer, urplay, zenporn, holodex, srmediathek, toggo, gronkh,
    ichinanalive, floatplane, onsen, pearvideo, pornotube, xboxclips, rinsefm, wrestleuniverse, canalsurmas, sen, trunews,
    gaskrank, monstercat, zetland, twentythreevideo, dctp,
);
