//! Q-dance Network (`q-dance.com/network/library/<id>`, `/network/live/<id>`): the page's Nuxt payload gives the
//! title and event, and the content API gives the HLS link to a signed-in member: the `_id-t-accounts-token` cookie of
//! a q-dance.com session (`--cookies`) is sent as its Authorization. Without it, LOGIN_REQUIRED; an account without the
//! needed membership level gets yt-dlp's "does not have access" answer. dx does not refresh an expired token itself.

use super::common::{cookie, nuxt2_data};
use crate::extract::util::{jnum, jstr, path_parts};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.host_str()?.trim_start_matches("www.") != "q-dance.com" {
        return None;
    }
    match path_parts(url).as_slice() {
        [n, k, id, ..] if n == "network" && (k == "library" || k == "live") && !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') => {
            Some(id.clone())
        }
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

/// The page data of a video (`data[0].data` of the Nuxt payload).
fn page_data(html: &str) -> Option<Value> {
    let v = nuxt2_data(html)?;
    let d = v["data"][0]["data"].clone();
    d.is_object().then_some(d)
}

/// The `exp` of a JWT access token (seconds), read without checking its signature.
fn jwt_exp(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = crate::extract::util::base64_decode(payload)?;
    serde_json::from_slice::<Value>(&bytes).ok()?["exp"].as_i64()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let token = cookie(http, "https://www.q-dance.com/", "_id-t-accounts-token")
        .ok_or_else(|| ExtractError::login("Q-dance: this video needs a signed-in Q-dance Network member (use --cookies)"))?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    if jwt_exp(&token).is_some_and(|e| e <= now - 120) {
        return Err(ExtractError::login("Q-dance: the session in --cookies has expired; open q-dance.com in the browser and export the cookies again"));
    }
    let (page_url, html) = http.get_text(url, &[]).await?;
    let data = page_data(&html).unwrap_or(Value::Null);
    let (status, stream) = http.get_json_status(&format!("https://dc9h6qmsoymbq.cloudfront.net/api/content/videos/{id}/url"), &[("Authorization", &token)]).await?;
    let hls = jstr(&stream, &["data", "url"]).filter(|u| u.starts_with("http"));
    let Some(hls) = hls else {
        if stream["error"]["code"].as_str() == Some("unauthorized") || status == 401 {
            return Err(ExtractError::login("Q-dance: your account does not have access to this content"));
        }
        return Err(ExtractError::unavailable("Q-dance: no active stream for this video"));
    };
    let is_live = data["type"].as_str().map(|t| t.eq_ignore_ascii_case("live"));
    Ok(Extracted::Video(Media {
        id,
        title: jstr(&data, &["title"]).map(|t| t.trim().to_string()).unwrap_or_else(|| "Q-dance".into()),
        extractor: "QDance".into(),
        webpage_url: page_url,
        description: jstr(&data, &["description"]).map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
        duration: jnum(&data, &["durationInSeconds"]).filter(|d| *d > 0.0),
        thumbnail: jstr(&data, &["thumbnail"]),
        channel: jstr(&data, &["event", "title"]),
        is_live,
        formats: vec![Format::hls("hls", &hls)],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://www.q-dance.com/network/library/146542138").as_deref(), Some("146542138"));
        assert_eq!(video_id("https://www.q-dance.com/network/live/149170353").as_deref(), Some("149170353"));
        assert_eq!(video_id("https://www.q-dance.com/network/library/-uRFKXwmRZGVnve7av9uqA").as_deref(), Some("-uRFKXwmRZGVnve7av9uqA"));
        assert!(!matches("https://www.q-dance.com/network/library"));
    }

    #[test]
    fn page() {
        let html = r#"<script>window.__NUXT__=(function(a,b,c,d,e,f){return {layout:"default",data:[{data:{id:"FB",title:"Sound Rush [LIVE] ",slug:"sound-rush",durationInSeconds:f,type:"VOD",description:c,event:{title:"Defqon.1"}},videoId:"146542138"}]}}(null,false,"",true,0,1829));</script>"#;
        let d = page_data(html).unwrap();
        assert_eq!(d["title"], "Sound Rush [LIVE] ");
        assert_eq!(d["durationInSeconds"], 1829);
        assert_eq!(d["event"]["title"], "Defqon.1");
        // {"exp":1700000000}
        assert_eq!(jwt_exp("x.eyJleHAiOjE3MDAwMDAwMDB9.y"), Some(1700000000));
    }
}
