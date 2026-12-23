//! Clipchamp shared videos (`clipchamp.com/watch/<id>`): the page's Next.js data names a Cloudflare Stream video,
//! played from the customer's stream domain as DASH and HLS.

use super::common::search;
use crate::extract::util::{date_from_unix, host, jstr, path_parts, unix_from_iso};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

fn video_id(url: &str) -> Option<String> {
    if host(url) != "clipchamp.com" {
        return None;
    }
    let p = path_parts(url);
    match p.as_slice() {
        [w, id, ..] if w == "watch" && !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') => Some(id.clone()),
        _ => None,
    }
}

pub fn matches(url: &str) -> bool {
    video_id(url).is_some()
}

fn next_data(page: &str) -> Option<Value> {
    let i = page.find(r#"<script id="__NEXT_DATA__""#)?;
    crate::extract::util::json_after(&page[i..], ">")
}

fn stream_url(sub: &str, path: &str, kind: &str) -> String {
    format!("https://{sub}.cloudflarestream.com/{path}/manifest/video.{kind}?parentOrigin=https%3A%2F%2Fclipchamp.com")
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = video_id(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let (_, page) = http.get_text(url, &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("Clipchamp: no such video (removed or private?)"),
        _ => e,
    })?;
    let data = next_data(&page).ok_or_else(|| ExtractError::parse("Clipchamp: no page data"))?;
    let v = &data["props"]["pageProps"]["video"];
    if !v.is_object() {
        return Err(ExtractError::unavailable("Clipchamp: no such video (removed or private?)"));
    }
    let loc = jstr(v, &["storage_location"]).unwrap_or_default();
    if loc != "cf_stream" {
        return Err(ExtractError::new("EXTRACTOR_FAILED", format!("Clipchamp: unsupported clip storage location {loc:?}")));
    }
    let path = jstr(v, &["download_url"]).ok_or_else(|| ExtractError::parse("Clipchamp: no stream id"))?;
    let sub = match http.get_text(&format!("https://iframe.cloudflarestream.com/{path}"), &[]).await {
        Ok((_, iframe)) => search(r#"\bcustomer-domain-prefix=["']([\w-]+)["']"#, &iframe),
        Err(_) => None,
    }
    .unwrap_or_else(|| "customer-2ut9yn3y6fta1yxe".into());
    let ts = jstr(v, &["created_at"]).and_then(|t| unix_from_iso(&t));
    let names: Vec<String> = ["first_name", "last_name"].iter().filter_map(|k| jstr(v, &["creator", k])).collect();
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: jstr(v, &["project", "project_name"]).unwrap_or(id),
        extractor: "Clipchamp".into(),
        webpage_url: url.to_string(),
        uploader: (!names.is_empty()).then(|| names.join(" ")),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        formats: vec![Format::dash("dash", &stream_url(&sub, &path, "mpd")), Format::hls("hls", &stream_url(&sub, &path, "m3u8"))],
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(video_id("https://clipchamp.com/watch/gRXZ4ZhdDaU").as_deref(), Some("gRXZ4ZhdDaU"));
        assert_eq!(video_id("https://clipchamp.com/en/"), None);
        assert_eq!(
            stream_url("customer-x", "abc", "m3u8"),
            "https://customer-x.cloudflarestream.com/abc/manifest/video.m3u8?parentOrigin=https%3A%2F%2Fclipchamp.com"
        );
    }

    #[test]
    fn page() {
        let p = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"video":{"storage_location":"cf_stream"}}}}</script>"#;
        assert_eq!(jstr(&next_data(p).unwrap(), &["props", "pageProps", "video", "storage_location"]).as_deref(), Some("cf_stream"));
    }
}
