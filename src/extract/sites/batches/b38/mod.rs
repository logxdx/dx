//! Batch 38 of sites ported from yt-dlp (wave 8, sites with no Tranco rank): Amadeus TV, the Bundestag media library,
//! CloudyCDN/Backscreen embeds, Dangal Play, TTingLive (FlexTV), German UPA, Harpodeon, ITProTV, LIVESTREAMFAILS,
//! Mzaalo, Nitter instances, Parti, Polsat Go, Radio Kapitał, Sauce+, SovietsCloset, Szombathelyi TV, Telecaribe
//! Play, VOD Platform/KwikMotion and WeVidi.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod amadeustv;
mod bundestag;
mod cloudycdn;
mod common;
mod dangalplay;
mod flextv;
mod germanupa;
mod harpodeon;
mod itprotv;
mod js;
mod livestreamfails;
mod mzaalo;
mod nitter;
mod parti;
mod polsatgo;
mod radiokapital;
mod sauceplus;
mod sovietscloset;
mod sztvhu;
mod telecaribe;
mod vodplatform;
mod wevidi;

pub fn claims(url: &str) -> bool {
    amadeustv::matches(url)
        || bundestag::matches(url)
        || cloudycdn::matches(url)
        || dangalplay::matches(url)
        || flextv::matches(url)
        || germanupa::matches(url)
        || harpodeon::matches(url)
        || itprotv::matches(url)
        || livestreamfails::matches(url)
        || mzaalo::matches(url)
        || nitter::matches(url)
        || parti::matches(url)
        || polsatgo::matches(url)
        || radiokapital::matches(url)
        || sauceplus::matches(url)
        || sovietscloset::matches(url)
        || sztvhu::matches(url)
        || telecaribe::matches(url)
        || vodplatform::matches(url)
        || wevidi::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if amadeustv::matches(url) {
        return Some(amadeustv::extract(http, url).await);
    }
    if bundestag::matches(url) {
        return Some(bundestag::extract(http, url).await);
    }
    if cloudycdn::matches(url) {
        return Some(cloudycdn::extract(http, url).await);
    }
    if dangalplay::matches(url) {
        return Some(dangalplay::extract(http, url).await);
    }
    if flextv::matches(url) {
        return Some(flextv::extract(http, url).await);
    }
    if germanupa::matches(url) {
        return Some(germanupa::extract(http, url).await);
    }
    if harpodeon::matches(url) {
        return Some(harpodeon::extract(http, url).await);
    }
    if itprotv::matches(url) {
        return Some(itprotv::extract(http, url).await);
    }
    if livestreamfails::matches(url) {
        return Some(livestreamfails::extract(http, url).await);
    }
    if mzaalo::matches(url) {
        return Some(mzaalo::extract(http, url).await);
    }
    if nitter::matches(url) {
        return Some(nitter::extract(http, url).await);
    }
    if parti::matches(url) {
        return Some(parti::extract(http, url).await);
    }
    if polsatgo::matches(url) {
        return Some(polsatgo::extract(http, url).await);
    }
    if radiokapital::matches(url) {
        return Some(radiokapital::extract(http, url).await);
    }
    if sauceplus::matches(url) {
        return Some(sauceplus::extract(http, url).await);
    }
    if sovietscloset::matches(url) {
        return Some(sovietscloset::extract(http, url).await);
    }
    if sztvhu::matches(url) {
        return Some(sztvhu::extract(http, url).await);
    }
    if telecaribe::matches(url) {
        return Some(telecaribe::extract(http, url).await);
    }
    if vodplatform::matches(url) {
        return Some(vodplatform::extract(http, url).await);
    }
    if wevidi::matches(url) {
        return Some(wevidi::extract(http, url).await);
    }
    None
}
