//! Blerp soundbites (`blerp.com/soundbites/<id>`) through the site's GraphQL API: the bite's MP3, title, owner and
//! keywords.

use super::common::{post_json_status, re};
use crate::extract::util::{date_from_unix, jnum, jstr, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};
use std::sync::OnceLock;

const QUERY: &str = "query webBitePageGetBite($_id: MongoID!) { web { biteById(_id: $_id) { _id title userKeywords keywords description createdAt playCount ownerObject { _id username } image { original { url } } audio { original { url } mp3 { url } } } } }";

fn bite_id(url: &str) -> Option<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    re(&RE, r"^https?://(?:www\.)?blerp\.com/soundbites/([0-9a-zA-Z]+)").captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    bite_id(url).is_some()
}

fn parse(b: &Value, url: &str) -> Result<Media> {
    let id = jstr(b, &["_id"]).ok_or_else(|| ExtractError::unavailable("Blerp: no such soundbite"))?;
    let mp3 = jstr(b, &["audio", "mp3", "url"]).or_else(|| jstr(b, &["audio", "original", "url"])).ok_or_else(|| ExtractError::unavailable("Blerp: this soundbite has no audio"))?;
    let ts = jstr(b, &["createdAt"]).and_then(|t| unix_from_iso(&t));
    Ok(Media {
        title: jstr(b, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "blerp".into(),
        webpage_url: url.to_string(),
        description: jstr(b, &["description"]),
        uploader: jstr(b, &["ownerObject", "username"]).map(|s| s.trim().to_string()),
        uploader_id: jstr(b, &["ownerObject", "_id"]),
        view_count: jnum(b, &["playCount"]).map(|n| n as u64),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        thumbnail: jstr(b, &["image", "original", "url"]),
        tags: b["userKeywords"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
        formats: vec![Format::http("mp3", &mp3, "mp3").audio_only("mp3")],
        ..Default::default()
    })
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = bite_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let body = json!({ "operationName": "webBitePageGetBite", "query": QUERY, "variables": { "_id": id } });
    let (status, v) = post_json_status(http, "https://api.blerp.com/graphql", &body, &[]).await?;
    if status >= 400 && v.is_null() {
        return Err(ExtractError::new("HTTP_STATUS", format!("Blerp answered {status}")));
    }
    let b = &v["data"]["web"]["biteById"];
    if b.is_null() {
        let err = jstr(&v, &["errors", "0", "message"]).unwrap_or_else(|| "no such soundbite".into());
        return Err(ExtractError::unavailable(format!("Blerp: {err}")));
    }
    Ok(Extracted::Video(parse(b, url)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_data() {
        assert_eq!(bite_id("https://blerp.com/soundbites/6320fe8745636cb4dd677a5a").as_deref(), Some("6320fe8745636cb4dd677a5a"));
        assert!(bite_id("https://blerp.com/categories/x").is_none());
        let b = serde_json::json!({"_id": "6320fe8745636cb4dd677a5a", "title": "Samsung Galaxy S8 Over the Horizon Ringtone 2016",
            "userKeywords": ["samsung", " galaxy ", ""], "ownerObject": {"_id": "5fb8", "username": "luminousaj"},
            "audio": {"mp3": {"url": "https://cdn.blerp.com/normalized/1942"}}});
        let m = parse(&b, "https://u").unwrap();
        assert_eq!(m.tags, vec!["samsung", "galaxy"]);
        assert_eq!(m.formats[0].ext, "mp3");
        assert_eq!(m.uploader.as_deref(), Some("luminousaj"));
    }
}
