//! Clyp (`clyp.it/<id>`, `?token=` for private clips): the API's Ogg and MP3 links, plus the original WAV stream
//! the page offers (`var wavStreamUrl = "..."`).

use super::common::search;
use crate::extract::util::{enc, jnum, jstr, path_parts, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn audio_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "clyp.it" {
        return None;
    }
    let p = path_parts(url);
    let id = p.first()?;
    (p.len() == 1 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())).then(|| id.clone())
}

pub fn matches(url: &str) -> bool {
    audio_id(url).is_some()
}

fn api_formats(v: &Value) -> Vec<Format> {
    let mut out: Vec<Format> = Vec::new();
    for secure in ["", "Secure"] {
        for ext in ["Ogg", "Mp3"] {
            let id = format!("{secure}{ext}");
            let Some(u) = jstr(v, &[&format!("{id}Url")]) else { continue };
            out.push(Format::http(&id, &u, &ext.to_lowercase()).audio_only(&ext.to_lowercase()));
        }
    }
    out
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = audio_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let token = query_param(url, "token");
    let api = match &token {
        Some(t) => format!("https://api.clyp.it/{id}?token={}", enc(t)),
        None => format!("https://api.clyp.it/{id}"),
    };
    let v = http.get_json(&api, &[]).await.map_err(|e| {
        if e.code == "NOT_FOUND" {
            ExtractError::unavailable("Clyp: this upload does not exist or is private")
        } else {
            e
        }
    })?;
    let title = jstr(&v, &["Title"]).ok_or_else(|| ExtractError::parse("Clyp: no title in the API answer"))?;
    let mut formats = api_formats(&v);
    if let Ok((_, page)) = http.get_text(url, &[]).await {
        if let Some(w) = search(&page, &[r#"var\s*wavStreamUrl\s*=\s*["'](https?://[^'"]+)"#]) {
            formats.push(Format::http("wavStreamUrl", &w, "wav").audio_only("wav"));
        }
    }
    if formats.is_empty() {
        return Err(ExtractError::unavailable("Clyp: no audio for this upload"));
    }
    let ts = jstr(&v, &["DateCreated"]).and_then(|d| unix_from_iso(&d));
    Ok(Extracted::Video(Media {
        id,
        title,
        extractor: "Clyp".into(),
        webpage_url: url.to_string(),
        description: jstr(&v, &["Description"]).filter(|d| !d.is_empty()),
        duration: jnum(&v, &["Duration"]),
        timestamp: ts,
        upload_date: ts.map(crate::extract::util::date_from_unix),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(audio_id("https://clyp.it/iynkjk4b").as_deref(), Some("iynkjk4b"));
        assert_eq!(audio_id("https://clyp.it/b04p1odi?token=b0078e077e15835845c528a44417719d").as_deref(), Some("b04p1odi"));
        assert!(!matches("https://clyp.it/user/abc"));
        assert!(!matches("https://clyp.it/Upload"));
    }

    #[test]
    fn formats() {
        let v: Value = serde_json::from_str(r#"{"Mp3Url":"https://a.clyp.it/x.mp3","SecureMp3Url":"https://a.clyp.it/x.mp3","OggUrl":"https://a.clyp.it/x.ogg"}"#).unwrap();
        let f = api_formats(&v);
        assert_eq!(f.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>(), vec!["Ogg", "Mp3", "SecureMp3"]);
        assert!(f[0].is_audio_only());
    }
}
