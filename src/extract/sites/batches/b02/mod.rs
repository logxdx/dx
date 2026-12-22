//! Batch 02 of sites ported from yt-dlp: Mail.Ru, Yandex video, Dzen channels, Sohu, Sina and Baidu Video.
//!
//! To add a site: `mod site;` here, then `site::matches(url)` in `claims` and a
//! `if site::matches(url) { return Some(site::extract(http, url).await); }` line in `extract`.

#![allow(unused_imports)]
use crate::extract::{Extracted, Http, Result};

mod baidu;
mod mailru;
mod sina;
mod sohu;
mod yandexvideo;
mod zen_channel;

pub fn claims(url: &str) -> bool {
    mailru::matches(url) || yandexvideo::matches(url) || zen_channel::matches(url) || sohu::matches(url) || sina::matches(url) || baidu::matches(url)
}

pub async fn extract(http: &Http, url: &str) -> Option<Result<Extracted>> {
    if mailru::matches(url) {
        return Some(mailru::extract(http, url).await);
    }
    if yandexvideo::matches(url) {
        return Some(yandexvideo::extract(http, url).await);
    }
    if zen_channel::matches(url) {
        return Some(zen_channel::extract(http, url).await);
    }
    if sohu::matches(url) {
        return Some(sohu::extract(http, url).await);
    }
    if sina::matches(url) {
        return Some(sina::extract(http, url).await);
    }
    if baidu::matches(url) {
        return Some(baidu::extract(http, url).await);
    }
    None
}
