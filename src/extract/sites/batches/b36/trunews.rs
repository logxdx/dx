//! TruNews streams (`trunews.com/stream/<slug>`): the Zype catalogue (with the site's public app key) maps the slug to
//! a Zype video, which dx's Zype player extractor then reads.

use super::common::re;
use crate::extract::util::{enc, jstr};
use crate::extract::{ExtractError, Extracted, Http, Result};
use std::sync::OnceLock;

const APP_KEY: &str = "PUVKp9WgGUb3-JUw6EqafLx8tFVP6VKZTWbUOR-HOm__g4fNDt1bCsm_LgYf_k9H";
const ZYPE_EMBED: &str = "https://player.zype.com/embed/{id}.js?api_key=X5XnahkjCwJrT_l5zUqypnaLEObotyvtUKJWWlONxDoHVjP8vqxlArLV8llxMbyt";

fn slug(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?trunews\.com/stream/([^/?#&]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    slug(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let slug = slug(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let api = format!("https://api.zype.com/videos?app_key={APP_KEY}&per_page=1&active=true&friendly_title={}", enc(&slug));
    let (status, v) = http.get_json_status(&api, &[]).await?;
    if let Some(msg) = jstr(&v, &["message"]).filter(|_| status >= 400 || v["response"].is_null()) {
        // Since 2025 Zype answers "Your account has been suspended." for TruNews's catalogue.
        return Err(ExtractError::unavailable(format!("TruNews: Zype answered: {msg}")));
    }
    let id = jstr(&v, &["response", "0", "_id"]).ok_or_else(|| ExtractError::unavailable("TruNews: video not found"))?;
    Ok(Extracted::Url { url: ZYPE_EMBED.replace("{id}", &id) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            slug("https://www.trunews.com/stream/will-democrats-stage-a-circus").as_deref(),
            Some("will-democrats-stage-a-circus")
        );
        assert!(!matches("https://www.trunews.com/article/x"));
        // The Zype player extractor (batch b29) claims the embed link handed on.
        assert!(crate::extract::sites::batches::claims(&ZYPE_EMBED.replace("{id}", "5c5a21e65d3c196e1c0020cc")));
    }
}
