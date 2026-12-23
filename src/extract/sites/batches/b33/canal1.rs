//! Canal 1, the Colombian channel (`canal1.com.co/<section>/<slug>/`, `noticias.canal1.com.co/...`): the article's
//! video is an embed named in the page's JSON-LD (`"embedUrl"`: Mediastream, or YouTube on today's `/videos/` pages),
//! which dx's own extractor for it plays.

use super::common::cap;
use crate::extract::{ExtractError, Extracted, Http, Result};

fn display_id(url: &str) -> Option<String> {
    cap(r"^https?://(?:www\.|noticias\.)?canal1\.com\.co/(?:[^?#&])+/([\w-]+)", url, "")
}

pub fn matches(url: &str) -> bool {
    display_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    display_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, html) = http.get_text(url, &[]).await?;
    // Only the JSON-LD names the article's own video; the page data's `"video":{"src":..}` objects are mostly the
    // related articles' videos.
    let embed = cap(r#""embedUrl"\s*:\s*"([^"]+)"#, &html, "").ok_or_else(|| ExtractError::unavailable("Canal 1: no video on this page"))?;
    Ok(Extracted::Url { url: embed.replace("\\/", "/") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            display_id("https://canal1.com.co/noticias/napa-i-una-cadena-de-produccion-de-arroz-que-se-quedo-en-veremos-y-abandonada-en-el-departamento-del-choco/").as_deref(),
            Some("napa-i-una-cadena-de-produccion-de-arroz-que-se-quedo-en-veremos-y-abandonada-en-el-departamento-del-choco")
        );
        assert_eq!(display_id("https://noticias.canal1.com.co/noticias/tropa-oficial-y-tropa-ilegal/").as_deref(), Some("tropa-oficial-y-tropa-ilegal"));
        assert!(!matches("https://canal1.com.co/"));
    }
}
