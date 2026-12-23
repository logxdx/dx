//! GoTo Stage webinar recordings (`gotostage.com/channel/<channel>/recording/<id>/watch`): the content API names the
//! recording; its file link is handed out after the viewer registration the player does (with yt-dlp's placeholder
//! registrant, as the site asks for no real details to watch a public recording).

use crate::extract::util::{host, jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::{json, Value};

fn recording_id(url: &str) -> Option<String> {
    if host(url) != "gotostage.com" {
        return None;
    }
    let p = path_parts(url);
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    match p.as_slice() {
        [c, ch, r, id, w, ..] if c == "channel" && ok(ch) && r == "recording" && ok(id) && w == "watch" => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    recording_id(url).is_some()
}

fn registration(meta: &Value) -> Option<Value> {
    Some(json!({
        "product": jstr(meta, &["product"])?,
        "resourceType": jstr(meta, &["contentType"])?,
        "productReferenceKey": jstr(meta, &["productRefKey"])?,
        "firstName": "foo",
        "lastName": "bar",
        "email": "foobar@example.com",
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = recording_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let list = http.get_json(&format!("https://api.gotostage.com/contents?ids={id}"), &[]).await?;
    let meta = list.as_array().and_then(|a| a.first()).cloned().ok_or_else(|| ExtractError::unavailable("GoTo Stage: no such recording"))?;
    let body = registration(&meta).ok_or_else(|| ExtractError::parse("GoTo Stage: recording without registration details"))?;
    // A repeat registration answers 409 with the same key, so read the body whatever the status.
    let r = http
        .client()
        .post("https://api-registrations.logmeininc.com/registrations")
        .header("User-Agent", &http.user_agent)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| ExtractError::new("NETWORK", e.to_string()))?;
    let reg: Value = r.json().await.map_err(|e| ExtractError::parse(format!("GoTo Stage: registration answer not JSON ({e})")))?;
    let key = jstr(&reg, &["registrationKey"]).ok_or_else(|| ExtractError::new("EXTRACTOR_FAILED", "GoTo Stage: registration gave no key"))?;
    let asset = http.get_json(&format!("https://api.gotostage.com/contents/{id}/asset"), &[("x-registrantkey", &key)]).await?;
    let file = jstr(&asset, &["cdnLocation"]).ok_or_else(|| ExtractError::unavailable("GoTo Stage: no file for this recording"))?;
    Ok(Extracted::Video(Media {
        title: jstr(&meta, &["title"]).unwrap_or_else(|| id.clone()),
        id,
        extractor: "GoToStage".into(),
        webpage_url: url.to_string(),
        duration: jnum(&meta, &["duration"]),
        is_live: Some(false),
        formats: vec![Format::http("mp4", &file, "mp4")],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(
            recording_id("https://www.gotostage.com/channel/8901680603948959494/recording/60bb55548d434f21b9ce4f0e225c4895/watch").as_deref(),
            Some("60bb55548d434f21b9ce4f0e225c4895")
        );
        assert!(matches(
            "https://www.gotostage.com/channel/bacc3d3535b34bafacc3f4ef8d4df78a/recording/831e74cd3e0042be96defba627b6f676/watch?source=HOMEPAGE"
        ));
        assert!(!matches("https://www.gotostage.com/channel/bacc3d3535b34bafacc3f4ef8d4df78a"));
        let r = registration(&json!({"product": "g2w", "contentType": "recording", "productRefKey": "k"})).unwrap();
        assert_eq!(r["resourceType"], "recording");
    }
}
