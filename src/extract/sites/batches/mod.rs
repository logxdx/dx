//! Sites ported from yt-dlp in batches. Each batch (`bNN/`) is one port's own directory: its `mod.rs` lists its sites in
//! `claims` and `extract`, so ports made side by side never edit the same lines. A batch's `extract` answers `None` for
//! a link it turns down after a look (the next batch, yt-dlp's extractor and then the page scan get it).

use super::super::{Extracted, Http, Result};

pub mod b01;
pub mod b02;
pub mod b03;
pub mod b04;
pub mod b05;
pub mod b06;
pub mod b07;
pub mod b08;
pub mod b09;
pub mod b10;
pub mod b11;
pub mod b12;
pub mod b13;
pub mod b14;
pub mod b15;
pub mod b16;

/// Whether a batch's extractor takes `url`.
pub fn claims(url: &str) -> bool {
    b01::claims(url) || b02::claims(url) || b03::claims(url) || b04::claims(url) || b05::claims(url) || b06::claims(url) || b07::claims(url) || b08::claims(url) || b09::claims(url) || b10::claims(url) || b11::claims(url) || b12::claims(url) || b13::claims(url) || b14::claims(url) || b15::claims(url) || b16::claims(url)
}

/// The first batch that takes `url` extracts it.
pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if b01::claims(url) {
        if let Some(r) = b01::extract(http, url).await {
            return Some(r);
        }
    }
    if b02::claims(url) {
        if let Some(r) = b02::extract(http, url).await {
            return Some(r);
        }
    }
    if b03::claims(url) {
        if let Some(r) = b03::extract(http, url).await {
            return Some(r);
        }
    }
    if b04::claims(url) {
        if let Some(r) = b04::extract(http, url).await {
            return Some(r);
        }
    }
    if b05::claims(url) {
        if let Some(r) = b05::extract(http, url).await {
            return Some(r);
        }
    }
    if b06::claims(url) {
        if let Some(r) = b06::extract(http, url).await {
            return Some(r);
        }
    }
    if b07::claims(url) {
        if let Some(r) = b07::extract(http, url).await {
            return Some(r);
        }
    }
    if b08::claims(url) {
        if let Some(r) = b08::extract(http, url).await {
            return Some(r);
        }
    }
    if b09::claims(url) {
        if let Some(r) = b09::extract(http, url).await {
            return Some(r);
        }
    }
    if b10::claims(url) {
        if let Some(r) = b10::extract(http, url).await {
            return Some(r);
        }
    }
    if b11::claims(url) {
        if let Some(r) = b11::extract(http, url).await {
            return Some(r);
        }
    }
    if b12::claims(url) {
        if let Some(r) = b12::extract(http, url).await {
            return Some(r);
        }
    }
    if b13::claims(url) {
        if let Some(r) = b13::extract(http, url).await {
            return Some(r);
        }
    }
    if b14::claims(url) {
        if let Some(r) = b14::extract(http, url).await {
            return Some(r);
        }
    }
    if b15::claims(url) {
        if let Some(r) = b15::extract(http, url).await {
            return Some(r);
        }
    }
    if b16::claims(url) {
        if let Some(r) = b16::extract(http, url).await {
            return Some(r);
        }
    }
    None
}
