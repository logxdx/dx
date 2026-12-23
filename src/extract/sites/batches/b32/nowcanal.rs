//! NOW (`nowcanal.pt/<section...>/detalhe/<slug>`): the page's `videoHandler.addBrightcoveVideoWithJson([...])` names
//! the Brightcove video, handed to dx's Brightcove extractor on NOW's player (account 6108484330001).

use super::common::{get_text_truncating, js_after, re};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

const BC: &str = "https://players.brightcove.net/6108484330001/chhIqzukMq_default/index.html?videoId=";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?nowcanal\.pt(?:/[\w-]+)+/detalhe/([\w-]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

fn brightcove_id(html: &str) -> Option<String> {
    let v = js_after(html, r"videoHandler\.addBrightcoveVideoWithJson\(\[")?;
    jstr(&v, &["brightcoveVideoId"])
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    // The server ends the connection without a TLS close_notify, after the whole page.
    let html = get_text_truncating(http, url, &[]).await?;
    let id = brightcove_id(&html).ok_or_else(|| ExtractError::unavailable("NOW: no video on this page"))?;
    Ok(Extracted::Url { url: format!("{BC}{id}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_page() {
        assert_eq!(
            slug("https://www.nowcanal.pt/ultimas/detalhe/pedro-sousa-hjulmand-pode-ter-uma-saida-limpa-do-sporting-daqui-a-um-ano").as_deref(),
            Some("pedro-sousa-hjulmand-pode-ter-uma-saida-limpa-do-sporting-daqui-a-um-ano")
        );
        assert!(matches("https://www.nowcanal.pt/programas/frente-a-frente/detalhe/frente-a-frente-eva-cruzeiro-ps-e-rita-matias-chega"));
        assert!(!matches("https://www.nowcanal.pt/ultimas"));
        let html = r#"<script>videoHandler.addBrightcoveVideoWithJson([{"title":"Pedro","file":null,"brightcoveVideoId":"6376598467112"}]);</script>"#;
        assert_eq!(brightcove_id(html).as_deref(), Some("6376598467112"));
    }
}
