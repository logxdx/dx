//! Vocaroo (`vocaroo.com/<id>`, `vocaroo.com/embed/<id>`, `voca.ro/<id>`): a voice recording, one MP3 on the media
//! host (`media1.vocaroo.com` for 10-character ids and 12-character ids starting with `1`, else `media.vocaroo.com`).

use super::common::re;
use crate::extract::util::date_from_unix;
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use std::sync::OnceLock;

const REFERER: &str = "https://vocaroo.com/";

fn audio_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let c = re(&RE, r"^https?://(?:www\.)?(?:vocaroo\.com|voca\.ro)/(?:embed/)?(\w+)/?(?:[?#]|$)").captures(url)?;
    let id = c[1].to_string();
    // Site pages (`/upload`, `/about`) are words; recording ids are 10+ characters of mixed case and digits.
    (id.len() >= 10 && id.chars().any(|c| c.is_ascii_digit())).then_some(id)
}

pub fn matches(url: &str) -> bool {
    audio_id(url).is_some()
}

fn media_url(id: &str) -> String {
    let sub = if id.len() == 10 || (id.len() == 12 && id.starts_with('1')) { "media1" } else { "media" };
    format!("https://{sub}.vocaroo.com/mp3/{id}")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = audio_id(url).ok_or_else(|| ExtractError::unavailable("Vocaroo: no recording id in this link"))?;
    let u = media_url(&id);
    let r = http
        .client()
        .head(&u)
        .header("User-Agent", &http.user_agent)
        .header("Referer", REFERER)
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", format!("{u}: {e}")))?;
    match r.status().as_u16() {
        404 | 410 => return Err(ExtractError::unavailable("Vocaroo: this recording is gone (expired or deleted)")),
        s if s >= 400 => return Err(ExtractError::new("HTTP_STATUS", format!("{u} answered {s}"))),
        _ => {}
    }
    let header = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let ts = header("x-bz-upload-timestamp").and_then(|t| t.parse::<f64>().ok()).map(|t| (t / 1000.0) as i64);
    let mut f = Format::http("mp3", &u, "mp3").audio_only("mp3").header("Referer", REFERER);
    f.filesize = r.content_length().filter(|n| *n > 0);
    Ok(Extracted::Video(Media {
        title: format!("Vocaroo video #{id}"),
        id,
        extractor: "Vocaroo".into(),
        webpage_url: url.to_string(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![f],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(audio_id("https://vocaroo.com/1de8yA3LNe77").as_deref(), Some("1de8yA3LNe77"));
        assert_eq!(audio_id("https://vocaroo.com/embed/12WqtjLnpj6g?autoplay=0").as_deref(), Some("12WqtjLnpj6g"));
        assert_eq!(audio_id("https://voca.ro/12D52rgpzkB0").as_deref(), Some("12D52rgpzkB0"));
        assert!(audio_id("https://vocaroo.com/upload").is_none());
        assert_eq!(media_url("1de8yA3LNe77"), "https://media1.vocaroo.com/mp3/1de8yA3LNe77");
        assert_eq!(media_url("abcdefghij"), "https://media1.vocaroo.com/mp3/abcdefghij");
        assert_eq!(media_url("2de8yA3LNe77"), "https://media.vocaroo.com/mp3/2de8yA3LNe77");
    }
}
