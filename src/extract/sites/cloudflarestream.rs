//! Cloudflare Stream (`watch.cloudflarestream.com/<id>`, `iframe.videodelivery.net/<id>`,
//! `customer-<code>.cloudflarestream.com/<id>/iframe`, `embed.cloudflarestream.com/embed/<x>.js?video=<id>`, and the
//! `.../<id>/manifest/video.m3u8|mpd` links themselves). The id is a 32-hex video id or the signed token a site's
//! player was given. The video's HLS and DASH manifests are public for videos that don't require signed links; the
//! service keeps no title, so the id is the title. Pages that embed a Stream player are sent here by `generic`.

use crate::extract::util::{base64_decode, host, jstr, path_parts, query_param, unsmuggle_referer};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result, Thumbnail};
use std::collections::BTreeMap;

const DOMAINS: &[&str] = &["cloudflarestream.com", "videodelivery.net", "bytehighway.net"];

pub fn matches(url: &str) -> bool {
    video_ref(url).is_some()
}

fn is_id(s: &str) -> bool {
    (s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()))
        || (s.starts_with("eyJ") && s.split('.').count() == 3 && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
}

/// (the host the manifests are on, the id or token in the path).
fn video_ref(url: &str) -> Option<(String, String)> {
    let h = host(url);
    let domain = DOMAINS.iter().find(|d| h == **d || h.ends_with(&format!(".{d}")))?;
    let p = path_parts(url);
    let id = if p.first().map(String::as_str) == Some("embed") {
        query_param(url, "video")?
    } else {
        p.first()?.clone()
    };
    if !is_id(&id) {
        return None;
    }
    // A customer subdomain serves its own videos; the others are served from the bare domain.
    let base = if h.starts_with("customer-") { h.clone() } else if *domain == "bytehighway.net" { "bytehighway.net".into() } else { "cloudflarestream.com".into() };
    Some((base, id))
}

/// The video id inside a signed token (its `sub` claim), or the id itself.
fn real_id(id: &str) -> String {
    if !id.contains('.') {
        return id.to_string();
    }
    id.split('.')
        .nth(1)
        .and_then(base64_decode)
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| jstr(&v, &["sub"]))
        .unwrap_or_else(|| id.to_string())
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let (url, embedder) = unsmuggle_referer(&url.replace("%5F", "_").replace("%2D", "-"));
    let (base, token) = video_ref(&url).ok_or_else(|| ExtractError::unsupported(&url))?;
    let id = real_id(&token);
    let root = format!("https://{base}/{token}/");
    let hls = format!("{root}manifest/video.m3u8");
    let referer = embedder.unwrap_or_else(|| format!("https://iframe.videodelivery.net/{token}"));
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), referer.clone());
    // Probe the manifest once: a video that needs a signed link answers 401/403, a deleted one 404.
    match http.probe(&hls, &[("Referer", &referer)]).await {
        Ok(_) => {}
        Err(e) if e.code == "HTTP_FORBIDDEN" => {
            return Err(ExtractError::login("Cloudflare Stream: this video only plays through a signed link from the site that embeds it"))
        }
        Err(e) if e.code == "NOT_FOUND" => return Err(ExtractError::unavailable("Cloudflare Stream: no such video")),
        Err(e) => return Err(e),
    }
    let formats = vec![Format::hls("hls", &hls), Format::dash("dash", &format!("{root}manifest/video.mpd"))];
    let thumb = format!("{root}thumbnails/thumbnail.jpg");
    Ok(Extracted::Video(Media {
        id: id.clone(),
        title: id.clone(),
        extractor: "cloudflarestream".into(),
        webpage_url: format!("https://watch.cloudflarestream.com/{token}"),
        thumbnail: Some(thumb.clone()),
        thumbnails: vec![Thumbnail { url: thumb, width: None, height: None }],
        formats,
        http_headers: headers,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        let id = "31c9291ab41fac05471db4e73aa11717";
        let want = Some(("cloudflarestream.com".to_string(), id.to_string()));
        assert_eq!(video_ref(&format!("https://embed.cloudflarestream.com/embed/we4g.fla9.latest.js?video={id}")), want);
        assert_eq!(video_ref(&format!("https://watch.cloudflarestream.com/{id}")), want);
        assert_eq!(video_ref(&format!("https://cloudflarestream.com/{id}/manifest/video.mpd")), want);
        assert_eq!(video_ref(&format!("https://iframe.videodelivery.net/{id}?autoplay=1")), want);
        assert_eq!(
            video_ref(&format!("https://customer-aw5py76sw8wyqzmh.cloudflarestream.com/{id}/iframe")),
            Some(("customer-aw5py76sw8wyqzmh.cloudflarestream.com".to_string(), id.to_string()))
        );
        assert_eq!(video_ref("https://www.cloudflare.com/products/cloudflare-stream/"), None);
        assert_eq!(video_ref("https://cloudflarestream.com/pricing"), None);
        // A signed token names the video in its `sub` claim.
        let tok = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiI4OGQ0MTA4YTM2NDIwNzNlYWJhYWY4N2RhMTgyZDI2MyJ9.c2ln";
        assert!(matches(&format!("https://watch.cloudflarestream.com/{tok}")));
        assert_eq!(real_id(tok), "88d4108a3642073eabaaf87da182d263");
    }
}
