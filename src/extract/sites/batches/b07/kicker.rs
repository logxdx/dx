//! kicker.de videos (`kicker.de/<slug>/video`): a Dailymotion video (the page's `data-dmprivateid`), handed to dx's
//! Dailymotion extractor. kicker.de sits behind DataDome, whose bot check answers BLOCKED.

use super::common::page;
use crate::extract::util::path_parts;
use crate::extract::{ExtractError, Extracted, Http, Result};
use regex::Regex;
use std::sync::OnceLock;

pub fn matches(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    if u.host_str() != Some("www.kicker.de") {
        return false;
    }
    let p = path_parts(url);
    p.len() == 2 && p[1] == "video" && p[0].chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

fn dm_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"data-dmprivateid\s*=\s*['"](\w+)"#).unwrap());
    re.captures(html).map(|c| c[1].to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = page(http, url, "kicker.de", &[]).await?;
    let id = dm_id(&html).ok_or_else(|| ExtractError::unavailable("kicker.de: no video on this page"))?;
    Ok(Extracted::Url { url: format!("https://www.dailymotion.com/video/{id}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert!(matches("https://www.kicker.de/pogba-dembel-co-die-top-11-der-abloesefreien-spieler-905049/video"));
        assert!(matches("https://www.kicker.de/ex-unioner-in-der-bezirksliga-felix-kroos-vereinschallenge-in-pankow-902825/video"));
        assert!(!matches("https://www.kicker.de/bundesliga/startseite"));
        assert!(!matches("https://kicker.de/x/video"));
        assert_eq!(dm_id(r#"<div data-dmprivateid="km04mrK0DrRAVxy2GcA" class="x">"#).as_deref(), Some("km04mrK0DrRAVxy2GcA"));
    }
}
