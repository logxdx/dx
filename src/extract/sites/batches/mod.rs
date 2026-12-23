//! Sites ported from yt-dlp in batches. Each batch (`bNN/`) is one port's own directory: its `mod.rs` lists its sites in
//! `claims` and `extract`, so ports made side by side never edit the same lines. A batch's `extract` answers `None` for
//! a link it turns down after a look (the next batch and then the page scan get it). This file is generated
//! (`gen_slots.py`); an empty slot costs nothing.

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
pub mod b17;
pub mod b18;
pub mod b19;
pub mod b20;
pub mod b21;
pub mod b22;
pub mod b23;
pub mod b24;
pub mod b25;
pub mod b26;
pub mod b27;
pub mod b28;
pub mod b29;
pub mod b30;
pub mod b31;
pub mod b32;
pub mod b33;
pub mod b34;
pub mod b35;
pub mod b36;
pub mod b37;
pub mod b38;
pub mod b39;
pub mod b40;

/// Whether a batch's extractor takes `url`.
pub fn claims(url: &str) -> bool {
    b01::claims(url) || b02::claims(url) || b03::claims(url) || b04::claims(url) || b05::claims(url) || b06::claims(url) || b07::claims(url) || b08::claims(url) || b09::claims(url) || b10::claims(url) || b11::claims(url) || b12::claims(url) || b13::claims(url) || b14::claims(url) || b15::claims(url) || b16::claims(url) || b17::claims(url) || b18::claims(url) || b19::claims(url) || b20::claims(url) || b21::claims(url) || b22::claims(url) || b23::claims(url) || b24::claims(url) || b25::claims(url) || b26::claims(url) || b27::claims(url) || b28::claims(url) || b29::claims(url) || b30::claims(url) || b31::claims(url) || b32::claims(url) || b33::claims(url) || b34::claims(url) || b35::claims(url) || b36::claims(url) || b37::claims(url) || b38::claims(url) || b39::claims(url) || b40::claims(url)
}

/// Every batch's `claims`, for compiling their link patterns side by side (`sites::claims` on its first call).
pub const ALL_CLAIMS: &[fn(&str) -> bool] = &[
    b01::claims, b02::claims, b03::claims, b04::claims, b05::claims, b06::claims, b07::claims, b08::claims, b09::claims, b10::claims, b11::claims, b12::claims, b13::claims, b14::claims, b15::claims, b16::claims, b17::claims, b18::claims, b19::claims, b20::claims, b21::claims, b22::claims, b23::claims, b24::claims, b25::claims, b26::claims, b27::claims, b28::claims, b29::claims, b30::claims, b31::claims, b32::claims, b33::claims, b34::claims, b35::claims, b36::claims, b37::claims, b38::claims, b39::claims, b40::claims,
];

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
    if b17::claims(url) {
        if let Some(r) = b17::extract(http, url).await {
            return Some(r);
        }
    }
    if b18::claims(url) {
        if let Some(r) = b18::extract(http, url).await {
            return Some(r);
        }
    }
    if b19::claims(url) {
        if let Some(r) = b19::extract(http, url).await {
            return Some(r);
        }
    }
    if b20::claims(url) {
        if let Some(r) = b20::extract(http, url).await {
            return Some(r);
        }
    }
    if b21::claims(url) {
        if let Some(r) = b21::extract(http, url).await {
            return Some(r);
        }
    }
    if b22::claims(url) {
        if let Some(r) = b22::extract(http, url).await {
            return Some(r);
        }
    }
    if b23::claims(url) {
        if let Some(r) = b23::extract(http, url).await {
            return Some(r);
        }
    }
    if b24::claims(url) {
        if let Some(r) = b24::extract(http, url).await {
            return Some(r);
        }
    }
    if b25::claims(url) {
        if let Some(r) = b25::extract(http, url).await {
            return Some(r);
        }
    }
    if b26::claims(url) {
        if let Some(r) = b26::extract(http, url).await {
            return Some(r);
        }
    }
    if b27::claims(url) {
        if let Some(r) = b27::extract(http, url).await {
            return Some(r);
        }
    }
    if b28::claims(url) {
        if let Some(r) = b28::extract(http, url).await {
            return Some(r);
        }
    }
    if b29::claims(url) {
        if let Some(r) = b29::extract(http, url).await {
            return Some(r);
        }
    }
    if b30::claims(url) {
        if let Some(r) = b30::extract(http, url).await {
            return Some(r);
        }
    }
    if b31::claims(url) {
        if let Some(r) = b31::extract(http, url).await {
            return Some(r);
        }
    }
    if b32::claims(url) {
        if let Some(r) = b32::extract(http, url).await {
            return Some(r);
        }
    }
    if b33::claims(url) {
        if let Some(r) = b33::extract(http, url).await {
            return Some(r);
        }
    }
    if b34::claims(url) {
        if let Some(r) = b34::extract(http, url).await {
            return Some(r);
        }
    }
    if b35::claims(url) {
        if let Some(r) = b35::extract(http, url).await {
            return Some(r);
        }
    }
    if b36::claims(url) {
        if let Some(r) = b36::extract(http, url).await {
            return Some(r);
        }
    }
    if b37::claims(url) {
        if let Some(r) = b37::extract(http, url).await {
            return Some(r);
        }
    }
    if b38::claims(url) {
        if let Some(r) = b38::extract(http, url).await {
            return Some(r);
        }
    }
    if b39::claims(url) {
        if let Some(r) = b39::extract(http, url).await {
            return Some(r);
        }
    }
    if b40::claims(url) {
        if let Some(r) = b40::extract(http, url).await {
            return Some(r);
        }
    }
    None
}
