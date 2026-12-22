//! UN Web TV (`webtv.un.org/<lang>/asset/<k>/<id>`): the page's Kaltura entry, handed to dx's Kaltura extractor.

use super::common::search;
use crate::extract::sites::kaltura;
use crate::extract::util::{host, path_parts};
use crate::extract::{ExtractError, Extracted, Http, Result};

pub fn matches(url: &str) -> bool {
    if host(url) != "webtv.un.org" {
        return false;
    }
    let p = path_parts(url);
    let word = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    p.len() >= 4 && matches!(p[0].as_str(), "ar" | "zh" | "en" | "fr" | "ru" | "es") && p[1] == "asset" && word(&p[2]) && word(&p[3])
}

/// (partner id, entry id) from the page's player script.
fn kaltura_ids(html: &str) -> Option<(String, String)> {
    let partner = search(html, &[r"partnerId:\s*(\d+)"])?;
    let entry = search(html, &[r#"const\s+kentryID\s*=\s*["'](\w+)["']"#])?;
    Some((partner, entry))
}

/// The site's firewall answers 406 to a browser User-Agent from a client that isn't a browser; dx names itself.
const UA: &str = concat!("dx/", env!("CARGO_PKG_VERSION"));

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (_, html) = http.get_text(url, &[("User-Agent", UA)]).await?;
    let (partner, entry) = kaltura_ids(&html).ok_or_else(|| ExtractError::unavailable("UN Web TV: no video on this page"))?;
    Ok(Extracted::Url { url: kaltura::canonical(&partner, &entry) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert!(matches("https://webtv.un.org/en/asset/k1o/k1o7stmi6p"));
        assert!(!matches("https://webtv.un.org/en/schedule"));
        assert!(!matches("https://webtv.un.org/de/asset/k1o/k1o7stmi6p"));
        let h = "const kentryID = '1_o7stmi6p';\n ... kalturaPlayer.setup({ provider: { partnerId: 2503451 },";
        assert_eq!(kaltura_ids(h), Some(("2503451".into(), "1_o7stmi6p".into())));
    }
}
