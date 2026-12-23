//! AGalega (CRTVG's on-demand service, `agalega.gal/videos/[detail/]<id>-<slug>`): an anonymous token from the site,
//! then the Interactvty content API for the title/description and the resource API for the HLS.

use super::common::{media, search};
use crate::extract::util::jstr;
use crate::extract::{ExtractError, Extracted, Format, Http, Result};
use serde_json::json;

const API: &str = "https://api-agalega.interactvty.com/api/2.0/contents";

fn video_id(url: &str) -> Option<String> {
    search(url, &[r"^https?://(?:www\.)?agalega\.gal/videos/(?:detail/)?([0-9]+)"])
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let tok = http
        .post_json(
            "https://www.agalega.gal/api/fetch-api/jwt/token",
            &json!({"username": null, "password": null, "client": "crtvg", "checkExistsCookies": false}),
            &[("Origin", "https://www.agalega.gal"), ("Referer", "https://www.agalega.gal/")],
        )
        .await?;
    let access = jstr(&tok, &["access"]).ok_or_else(|| ExtractError::parse("AGalega: no access token"))?;
    let auth = format!("jwtok {access}");
    let h = [("Authorization", auth.as_str()), ("Origin", "https://www.agalega.gal"), ("Referer", "https://www.agalega.gal/")];
    let content = http
        .get_json(&format!("{API}/content/{id}/?optional_fields=image,is_premium,short_description,has_subtitle"), &h)
        .await
        .ok();
    let res = http.get_json(&format!("{API}/content_resources/{id}/?optional_fields=media_url"), &h).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("AGalega: no such video"),
        _ => e,
    })?;
    let formats: Vec<Format> = res["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| jstr(r, &["media_url"]))
        .filter(|u| u.starts_with("http"))
        .map(|u| Format::hls("hls", &u))
        .collect();
    if formats.is_empty() {
        let premium = content.as_ref().and_then(|c| c["is_premium"].as_bool()) == Some(true);
        return Err(if premium { ExtractError::login("AGalega: this video is for subscribers") } else { ExtractError::unavailable("AGalega: no stream for this video") });
    }
    let c = content.unwrap_or_default();
    let title = jstr(&c, &["name"]).unwrap_or_else(|| id.clone());
    let mut m = media("agalega:videos", &id, &title, url);
    m.formats = formats;
    m.description = jstr(&c, &["description"]).or_else(|| jstr(&c, &["short_description"]));
    m.thumbnail = jstr(&c, &["image"]).filter(|u| u.starts_with("http"));
    Ok(Extracted::Video(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(video_id("https://www.agalega.gal/videos/288664-lr-ninguencheconta").as_deref(), Some("288664"));
        assert_eq!(video_id("https://www.agalega.gal/videos/detail/296152-pulso-activo-7").as_deref(), Some("296152"));
        assert!(video_id("https://www.agalega.gal/programas/x").is_none());
    }
}
