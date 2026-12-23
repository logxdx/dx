//! KTH Play (`play.kth.se/media/<title>/<entry id>`): KTH's Kaltura MediaSpace, whose entries live on the NORDUnet
//! Kaltura server (partner 308).

use super::common::kaltura_entry;
use crate::extract::util::path_parts;
use crate::extract::{ExtractError, Extracted, Http, Result};

const SERVICE: &str = "https://api.kaltura.nordu.net";

pub fn matches(url: &str) -> bool {
    entry_id(url).is_some()
}

fn entry_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str() != Some("play.kth.se") {
        return None;
    }
    let p = path_parts(url);
    if p.len() < 2 {
        return None;
    }
    let id: String = p.last()?.chars().take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_').collect();
    (!id.is_empty()).then_some(id)
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = entry_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let m = kaltura_entry(http, SERVICE, "308", &id, "KTH", url).await?;
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            entry_id("https://play.kth.se/media/Lunch+breakA+De+nya+aff%C3%A4rerna+inom+Fordonsdalen/0_uoop6oz9").as_deref(),
            Some("0_uoop6oz9")
        );
        assert_eq!(entry_id("https://play.kth.se/media/t/0_abc123de?x=1").as_deref(), Some("0_abc123de"));
        assert!(entry_id("https://play.kth.se/").is_none());
        assert!(entry_id("https://www.kth.se/media/x/0_abc").is_none());
    }
}
