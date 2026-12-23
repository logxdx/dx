//! Wykop: a link ("dig", `wykop.pl/link/<id>`), a comment under it (`.../link/<id>/<slug>/komentarz/<id>`), a post
//! (`wykop.pl/wpis/<id>`) and a comment under a post (`.../wpis/<id>/<slug>#<id>`). Wykop hosts no video itself: the
//! entry's embedded media (YouTube, Streamable, ...) or the link's target is extracted instead. The API wants the
//! anonymous token the web front end gets with its public app key.

use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Http, Result};
use serde_json::{json, Value};

/// The web front end's public app key, sent by every browser that opens wykop.pl.
const APP_KEY: &str = "w53947240748";
const APP_SECRET: &str = "d537d9e0a7adc1510842059ae5316419";

#[derive(Debug, PartialEq)]
enum Kind {
    Dig(String),
    DigComment(String, String),
    Post(String),
    PostComment(String, String),
}

fn kind(url: &str) -> Option<Kind> {
    let cap = |p: &str| crate::extract::util::regex_cached(p).ok()?.captures(url).map(|c| (c[1].to_string(), c.get(2).map(|m| m.as_str().to_string())));
    if let Some((d, Some(c))) = cap(r"^https?://(?:www\.)?wykop\.pl/link/(\d+)/[^/]+/komentarz/(\d+)") {
        return Some(Kind::DigComment(d, c));
    }
    if let Some((d, _)) = cap(r"^https?://(?:www\.)?wykop\.pl/link/(\d+)") {
        return Some(Kind::Dig(d));
    }
    if let Some((p, Some(c))) = cap(r"^https?://(?:www\.)?wykop\.pl/wpis/(\d+)/[^/#]+#(\d+)") {
        return Some(Kind::PostComment(p, c));
    }
    cap(r"^https?://(?:www\.)?wykop\.pl/wpis/(\d+)").map(|(p, _)| Kind::Post(p))
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

async fn call(http: &Http, path: &str) -> Result<Value> {
    let auth = http.post_json("https://wykop.pl/api/v3/auth", &json!({"data": {"key": APP_KEY, "secret": APP_SECRET}}), &[]).await?;
    let token = jstr(&auth, &["data", "token"]).ok_or_else(|| ExtractError::parse("Wykop: no API token"))?;
    let d = http.get_json(&format!("https://wykop.pl/api/v3/{path}"), &[("Authorization", &format!("Bearer {token}"))]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Wykop: no such entry"),
        _ => e,
    })?;
    Ok(d["data"].clone())
}

/// The media an entry carries: its embed, or (for a link) the page it links to.
fn target(data: &Value) -> Option<String> {
    jstr(data, &["media", "embed", "url"]).or_else(|| jstr(data, &["source", "url"])).filter(|u| u.starts_with("http"))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let path = match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Dig(id) => format!("links/{id}"),
        Kind::DigComment(d, c) => format!("links/{d}/comments/{c}"),
        Kind::Post(id) => format!("entries/{id}"),
        Kind::PostComment(p, c) => format!("entries/{p}/comments/{c}"),
    };
    let data = call(http, &path).await?;
    let u = target(&data).ok_or_else(|| ExtractError::unavailable("Wykop: this entry has no video"))?;
    Ok(Extracted::Url { url: u })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(kind("https://wykop.pl/link/6912923/najbardziej-zrzedliwy-kot"), Some(Kind::Dig("6912923".into())));
        assert_eq!(
            kind("https://wykop.pl/link/6992589/strollowal-oszusta/komentarz/114540527/podobna-sytuacja"),
            Some(Kind::DigComment("6992589".into(), "114540527".into()))
        );
        assert_eq!(kind("https://wykop.pl/wpis/68893343/kot-koty-smiesznykotek"), Some(Kind::Post("68893343".into())));
        assert_eq!(kind("https://wykop.pl/wpis/70084873/test-test-test#249303979"), Some(Kind::PostComment("70084873".into(), "249303979".into())));
        assert!(!matches("https://wykop.pl/tag/kot"));
        let d = serde_json::json!({"media": {"embed": null}, "source": {"url": "http://www.youtube.com/watch?v=x"}});
        assert_eq!(target(&d).as_deref(), Some("http://www.youtube.com/watch?v=x"));
    }
}
