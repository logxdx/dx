//! Batch 06 of sites ported from yt-dlp: adult video sites (Stripchat, XVideos, Pornhub, Chaturbate, XNXX, the
//! TNAFlix network, EPORNER, SpankBang, YouPorn, RedTube, NoodleMagazine, ThisVid, YouJizz, Rule34Video), FC2 and
//! Photobucket.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod chaturbate;
mod common;
mod eporner;
mod fc2;
mod noodlemagazine;
mod photobucket;
mod pornhub;
mod redtube;
mod rule34video;
mod spankbang;
mod stripchat;
mod thisvid;
mod tnaflix;
mod xnxx;
mod xvideos;
mod youjizz;
mod youporn;

type Matcher = fn(&str) -> bool;

const SITES: &[(&str, Matcher)] = &[
    ("stripchat", stripchat::matches),
    ("xvideos", xvideos::matches),
    ("pornhub", pornhub::matches),
    ("chaturbate", chaturbate::matches),
    ("xnxx", xnxx::matches),
    ("tnaflix", tnaflix::matches),
    ("eporner", eporner::matches),
    ("spankbang", spankbang::matches),
    ("youporn", youporn::matches),
    ("redtube", redtube::matches),
    ("noodlemagazine", noodlemagazine::matches),
    ("thisvid", thisvid::matches),
    ("youjizz", youjizz::matches),
    ("rule34video", rule34video::matches),
    ("fc2", fc2::matches),
    ("photobucket", photobucket::matches),
];

pub fn claims(url: &str) -> bool {
    SITES.iter().any(|(_, m)| m(url))
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    let (name, _) = SITES.iter().find(|(_, m)| m(url))?;
    Some(match *name {
        "stripchat" => stripchat::extract(http, url).await,
        "xvideos" => xvideos::extract(http, url).await,
        "pornhub" => pornhub::extract(http, url).await,
        "chaturbate" => chaturbate::extract(http, url).await,
        "xnxx" => xnxx::extract(http, url).await,
        "tnaflix" => tnaflix::extract(http, url).await,
        "eporner" => eporner::extract(http, url).await,
        "spankbang" => spankbang::extract(http, url).await,
        "youporn" => youporn::extract(http, url).await,
        "redtube" => redtube::extract(http, url).await,
        "noodlemagazine" => noodlemagazine::extract(http, url).await,
        "thisvid" => thisvid::extract(http, url).await,
        "youjizz" => youjizz::extract(http, url).await,
        "rule34video" => rule34video::extract(http, url).await,
        "fc2" => fc2::extract(http, url).await,
        "photobucket" => photobucket::extract(http, url).await,
        _ => return None,
    })
}
