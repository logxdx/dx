//! Batch 11 of sites ported from yt-dlp: German, Austrian, Swiss, Dutch, Belgian and Nordic public media and news —
//! FAZ, WDR, ORF, NDR / N-JOY, MDR, SRG SSR, NZZ, NOS, De Telegraaf, VRT, TV 2 (Norway), DR Bonanza.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod common;
mod drbonanza;
mod faz;
mod mdr;
mod ndr;
mod nosnl;
mod nzz;
mod orf;
mod srgssr;
mod telegraaf;
mod tv2;
mod vrt;
mod wdr;

pub fn claims(url: &str) -> bool {
    faz::matches(url)
        || wdr::matches(url)
        || orf::matches(url)
        || ndr::matches(url)
        || mdr::matches(url)
        || srgssr::matches(url)
        || nzz::matches(url)
        || nosnl::matches(url)
        || telegraaf::matches(url)
        || vrt::matches(url)
        || tv2::matches(url)
        || drbonanza::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if faz::matches(url) {
        return Some(faz::extract(http, url).await);
    }
    if wdr::matches(url) {
        return Some(wdr::extract(http, url).await);
    }
    if orf::matches(url) {
        return Some(orf::extract(http, url).await);
    }
    if ndr::matches(url) {
        return Some(ndr::extract(http, url).await);
    }
    if mdr::matches(url) {
        return Some(mdr::extract(http, url).await);
    }
    if srgssr::matches(url) {
        return Some(srgssr::extract(http, url).await);
    }
    if nzz::matches(url) {
        return Some(nzz::extract(http, url).await);
    }
    if nosnl::matches(url) {
        return Some(nosnl::extract(http, url).await);
    }
    if telegraaf::matches(url) {
        return Some(telegraaf::extract(http, url).await);
    }
    if vrt::matches(url) {
        return Some(vrt::extract(http, url).await);
    }
    if tv2::matches(url) {
        return Some(tv2::extract(http, url).await);
    }
    if drbonanza::matches(url) {
        return Some(drbonanza::extract(http, url).await);
    }
    None
}
