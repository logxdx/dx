//! Batch 22 of sites ported from yt-dlp: Asia, the Middle East, Latin America and Oceania (e+, GMA Network, SBS
//! Korea, Liputan6, Maariv, Weverse, SHOWROOM, TapTap, Douyu, 56.com, Melon, radiko, Viu, NewsPicks, Israel National
//! News, TRT World, Press TV, ParlView, 9News, Caracol TV Play, MediaStream and Win Sports).
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod c56;
mod caracoltv;
mod common;
mod douyutv;
mod eplus;
mod gmanetwork;
mod israelnationalnews;
mod liputan6;
mod maariv;
mod mediastream;
mod melonvod;
mod newspicks;
mod ninenews;
mod parlview;
mod presstv;
mod radiko;
mod sbscokr;
mod showroomlive;
mod taptap;
mod trtworld;
mod viu;
mod weverse;

type Matcher = fn(&str) -> bool;

const SITES: &[(&str, Matcher)] = &[
    ("eplus", eplus::matches),
    ("gmanetwork", gmanetwork::matches),
    ("sbscokr", sbscokr::matches),
    ("liputan6", liputan6::matches),
    ("maariv", maariv::matches),
    ("showroomlive", showroomlive::matches),
    ("c56", c56::matches),
    ("melonvod", melonvod::matches),
    ("newspicks", newspicks::matches),
    ("israelnationalnews", israelnationalnews::matches),
    ("trtworld", trtworld::matches),
    ("presstv", presstv::matches),
    ("parlview", parlview::matches),
    ("ninenews", ninenews::matches),
    ("taptap", taptap::matches),
    ("mediastream", mediastream::matches),
    ("radiko", radiko::matches),
    ("caracoltv", caracoltv::matches),
    ("viu", viu::matches),
    ("douyutv", douyutv::matches),
    ("weverse", weverse::matches),
];

pub fn claims(url: &str) -> bool {
    SITES.iter().any(|(_, m)| m(url))
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    let (name, _) = SITES.iter().find(|(_, m)| m(url))?;
    Some(match *name {
        "eplus" => eplus::extract(http, url).await,
        "gmanetwork" => gmanetwork::extract(http, url).await,
        "sbscokr" => sbscokr::extract(http, url).await,
        "liputan6" => liputan6::extract(http, url).await,
        "maariv" => maariv::extract(http, url).await,
        "showroomlive" => showroomlive::extract(http, url).await,
        "c56" => c56::extract(http, url).await,
        "melonvod" => melonvod::extract(http, url).await,
        "newspicks" => newspicks::extract(http, url).await,
        "israelnationalnews" => israelnationalnews::extract(http, url).await,
        "trtworld" => trtworld::extract(http, url).await,
        "presstv" => presstv::extract(http, url).await,
        "parlview" => parlview::extract(http, url).await,
        "ninenews" => ninenews::extract(http, url).await,
        "taptap" => taptap::extract(http, url).await,
        "mediastream" => mediastream::extract(http, url).await,
        "radiko" => radiko::extract(http, url).await,
        "caracoltv" => caracoltv::extract(http, url).await,
        "viu" => viu::extract(http, url).await,
        "douyutv" => douyutv::extract(http, url).await,
        "weverse" => weverse::extract(http, url).await,
        _ => return None,
    })
}
