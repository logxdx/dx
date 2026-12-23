//! Duoplay (`duoplay.ee/<telecast>[/slug][?ep=<n>]`): the page's `<video-player manifest-url=... :episode=...>`
//! element gives the HLS link and the episode data; the stream wants a session token from `sts.euddn.net`, added to
//! every request as `?s=<token>`. Estonia only for most titles. The site's current pages build the player with
//! scripts and carry no `<video-player>` element: those answer EXTRACTOR_FAILED with the reason.

use super::common::{attributes, re};
use crate::extract::util::{date_from_unix, jnum, jstr, query_param, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;
use std::sync::OnceLock;

fn telecast(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://duoplay\.ee/(\d+)(?:[/?#]|$)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    telecast(url).is_some()
}

/// The attributes of the page's `<video-player>` element.
fn player(html: &str) -> Option<std::collections::HashMap<String, String>> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"(?is)<video-player\b[^>]*>").find(html).map(|m| attributes(m.as_str()))
}

fn media_from(ep: &Value, id: &str, url: &str, episode: Option<&str>, manifest: &str, session: &str) -> Media {
    let movie = jstr(ep, &["category"]).as_deref() == Some("movies");
    let ts = jstr(ep, &["airtime"]).and_then(|a| unix_from_iso(&format!("{}+02:00", a.trim())));
    let title = if movie {
        jstr(ep, &["title"])
    } else {
        jstr(ep, &["subtitle"]).or_else(|| episode.map(|e| format!("Episode {e}"))).or_else(|| jstr(ep, &["title"]))
    };
    let mut f = Format::hls("hls", manifest);
    f.segment_query = Some(format!("s={session}"));
    let sep = if manifest.contains('?') { '&' } else { '?' };
    f.url = format!("{manifest}{sep}s={session}");
    Media {
        id: id.to_string(),
        title: title.unwrap_or_else(|| id.to_string()),
        extractor: "Duoplay".into(),
        webpage_url: url.to_string(),
        description: jstr(ep, &["synopsis"]),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        playlist: if movie { None } else { jstr(ep, &["title"]) },
        duration: jnum(ep, &["duration"]),
        formats: vec![f],
        ..Default::default()
    }
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let tid = telecast(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let episode = query_param(url, "ep").filter(|e| e.chars().all(|c| c.is_ascii_digit()) && !e.is_empty());
    let id = match &episode {
        Some(e) => format!("{tid}_{e}"),
        None => tid,
    };
    let (_, html) = http.get_text(url, &[]).await?;
    let Some(p) = player(&html) else {
        return Err(ExtractError::new("EXTRACTOR_FAILED", "Duoplay: the page has no <video-player> element (the site now builds its player with scripts, which dx doesn't read yet)"));
    };
    let manifest = p.get("manifest-url").filter(|m| !m.is_empty()).ok_or_else(|| ExtractError::unavailable("Duoplay: no video found"))?.clone();
    let reg = http.get_json("https://sts.euddn.net/session/register", &[("Accept", "application/json"), ("X-Original-URI", manifest.as_str())]).await?;
    let session = jstr(&reg, &["session"]).ok_or_else(|| ExtractError::parse("Duoplay: no session token"))?;
    let ep: Value = p.get(":episode").and_then(|e| serde_json::from_str(e).ok()).unwrap_or(Value::Null);
    Ok(Extracted::Video(media_from(&ep, &id, url, episode.as_deref(), &manifest, &session)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn links_and_player() {
        assert_eq!(telecast("https://duoplay.ee/10162/morvad-mannikulas?ep=8").as_deref(), Some("10162"));
        assert_eq!(telecast("https://duoplay.ee/7573").as_deref(), Some("7573"));
        assert!(!matches("https://duoplay.ee/sarjad"));
        let html = r#"<video-player manifest-url="https://x/m.m3u8" :episode="{&quot;title&quot;:&quot;Mõrvad Männikulas&quot;,&quot;subtitle&quot;:&quot;Episode X&quot;,&quot;airtime&quot;:&quot;2024-02-12 21:00:00&quot;}"></video-player>"#;
        let p = player(html).unwrap();
        assert_eq!(p["manifest-url"], "https://x/m.m3u8");
        let ep: Value = serde_json::from_str(&p[":episode"]).unwrap();
        let m = media_from(&ep, "10162_8", "u", Some("8"), "https://x/m.m3u8", "tok");
        assert_eq!(m.title, "Episode X");
        assert_eq!(m.timestamp, Some(1707764400));
        assert_eq!(m.formats[0].url, "https://x/m.m3u8?s=tok");
        let mv = media_from(&json!({"category": "movies", "title": "Film"}), "1", "u", None, "https://x/m.m3u8", "t");
        assert_eq!(mv.title, "Film");
    }
}
