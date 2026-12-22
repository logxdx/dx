//! Batch 08 of sites ported from yt-dlp: Aparat, Zhihu, Xiaohongshu (RedNote), Kakao TV, TBS FREE.
//!
//! To add a site: `mod site;` here, then add it to the `sites!` list (order matters: the first that matches wins).

use crate::extract::{Extracted, Http, Result};

mod abc;
mod aparat;
mod common;
mod iqiyi;
mod itv;
mod ivi;
mod kakao;
mod tbsjp;
mod unsupported;
mod wppilot;
mod xiaohongshu;
mod youku;
mod zhihu;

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

sites!(aparat, zhihu, xiaohongshu, kakao, tbsjp, iqiyi, youku, ivi, abc, itv, wppilot, unsupported);
