//! National Geographic TV (`nationalgeographic.com/tv/watch/<id>`): the FOX API (see `fox.rs`) with Nat Geo's key.
//! Full episodes need a TV provider sign-in and play only in the US.

use super::fox::{extract_brand, Brand};
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

const NATGEO: Brand = Brand {
    name: "National Geographic",
    extractor: "nationalgeographic:tv",
    home: "https://www.nationalgeographic.com/tv/",
    key: "238bb0a0c2aba67922c48709ce0c06fd",
};

fn video_id(url: &str) -> Option<String> {
    if host(url) != "nationalgeographic.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [tv, watch, id, ..] if tv == "tv" && watch == "watch" && !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()) => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    extract_brand(http, url, &id, &NATGEO).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.nationalgeographic.com/tv/watch/6a875e6e734b479beda26438c9f21138/").as_deref(), Some("6a875e6e734b479beda26438c9f21138"));
        assert!(!matches("https://www.nationalgeographic.com/tv/shows/"));
        assert!(!matches("https://www.nationalgeographic.com/animals/article/x"));
    }
}
