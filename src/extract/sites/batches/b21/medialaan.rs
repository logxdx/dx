//! DPG Media's MyChannels videos (yt-dlp's Medialaan): a MyChannels embed (`mychannels.video/embed/<id>`,
//! `embed.mychannels.video/[sdk|script/]production/<id>`) and the video pages of DPG's Belgian and Dutch titles
//! (`hln.be/video/...-<id>`, `ad.nl/video/...~p<id>`, `bndestem.nl`, `gelderlander.nl`, `volkskrant.nl`, `7sur7.be`, ...).
//! The embed API wants the player's brand header; the brand comes from the embed page, or from the site the link
//! is on when that page can't be read.

use super::common::{clean, search};
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};

fn parse(url: &str) -> Option<String> {
    let re = crate::extract::util::regex_cached(
        r"^https?://(?:(?:embed\.)?mychannels.video/embed/|embed\.mychannels\.video/(?:s(?:dk|cript)/)?production/|(?:www\.)?(?:(?:7sur7|demorgen|hln|joe|qmusic)\.be|(?:[abe]d|bndestem|destentor|gelderlander|pzc|tubantia|volkskrant)\.nl)/videos?/(?:[^/?#]+/)*[^/?&#]+(?:-|~p))(\d+)",
    )
    .ok()?;
    re.captures(url).map(|c| c[1].to_string())
}

pub fn matches(url: &str) -> bool {
    parse(url).is_some()
}

/// The MyChannels brand of the site a link is on (`hln.be` -> `hln`), else AD's.
fn brand_of(url: &str) -> String {
    let h = crate::extract::util::host(url);
    let first = h.split('.').next().unwrap_or("");
    match first {
        "7sur7" | "demorgen" | "hln" | "joe" | "qmusic" | "ad" | "ed" | "bd" | "bndestem" | "destentor" | "gelderlander" | "pzc" | "tubantia" | "volkskrant" => {
            first.to_string()
        }
        _ => "ad".into(),
    }
}

fn resolution(q: &str) -> (Option<u32>, Option<u32>) {
    if let Some(c) = crate::extract::util::regex_cached(r"^(\d+)x(\d+)$").ok().and_then(|r| r.captures(q)) {
        return (c[1].parse().ok(), c[2].parse().ok());
    }
    (None, q.strip_suffix('p').and_then(|h| h.parse().ok()))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    let id = parse(url).ok_or_else(|| ExtractError::unsupported(url))?;
    let page_brand = match http.get_text(&format!("https://mychannels.video/embed/{id}"), &[]).await {
        Ok((_, page)) => crate::extract::util::json_after(&page, "window.mychannels.brand_config")
            .and_then(|b| jstr(&b, &["brand"]))
            .or_else(|| search(&page, &[r#"window\.mychannels\.brand_config\s*=\s*\{[^}]*?"brand"\s*:\s*"([^"]+)""#])),
        Err(_) => None,
    };
    let brand = page_brand.unwrap_or_else(|| brand_of(url));
    let r = http.get_json(&format!("https://api.mychannels.world/v1/embed/video/{id}"), &[("X-Mychannels-Brand", &brand)]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable("MyChannels: no such video"),
        // DPG Media's web application firewall refuses the request ("Access Denied").
        "HTTP_FORBIDDEN" => ExtractError::blocked("api.mychannels.world"),
        _ => e,
    })?;
    let mut formats = Vec::new();
    for s in r["streams"].as_array().into_iter().flatten() {
        let Some(u) = jstr(s, &["url"]).filter(|u| u.starts_with("http")) else { continue };
        if u.contains(".m3u8") {
            formats.push(Format::hls("hls", &u));
        } else {
            let q = jstr(s, &["quality"]).unwrap_or_else(|| "http".into());
            let ext = crate::extract::util::url_ext(&u).unwrap_or_else(|| "mp4".into());
            let mut f = Format::http(&q, &u, &ext);
            (f.width, f.height) = resolution(&q);
            formats.push(f);
        }
    }
    super::common::unique_ids(&mut formats);
    if formats.is_empty() {
        return Err(ExtractError::unavailable("MyChannels: no streams for this video"));
    }
    let ts = jnum(&r, &["publicationTimestampMs"]).map(|t| (t / 1000.0) as i64);
    Ok(Extracted::Video(Media {
        title: jstr(&r, &["title"]).and_then(|t| clean(&t)).unwrap_or_else(|| id.clone()),
        id,
        extractor: "Medialaan".into(),
        webpage_url: url.into(),
        description: jstr(&r, &["description"]).and_then(|d| clean(&d)),
        duration: jnum(&r, &["durationMs"]).filter(|d| *d >= 0.0).map(|d| (d / 1000.0).floor()),
        is_live: r["live"].as_bool(),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        tags: r["tags"].as_array().into_iter().flatten().filter_map(|t| jstr(t, &["title"])).collect(),
        thumbnail: jstr(&r, &["image", "baseUrl"]).filter(|u| u.starts_with("http")),
        channel: jstr(&r, &["channel", "title"]).or_else(|| jstr(&r, &["show", "title"])),
        channel_id: jstr(&r, &["channel", "id"]),
        uploader: jstr(&r, &["organisation", "title"]),
        uploader_id: jstr(&r, &["organisation", "id"]),
        formats,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse("https://www.bndestem.nl/video/de-terugkeer-van-ally-de-aap-en-wie-vertrekt-er-nog-bij-nac~p193993").as_deref(), Some("193993"));
        assert_eq!(
            parse("https://www.gelderlander.nl/video/kanalen/degelderlander~c320/series/snel-nieuws~s984/noodbevel-in-doetinchem~p194093").as_deref(),
            Some("194093")
        );
        assert_eq!(parse("https://www.7sur7.be/videos/production/lla-tendance-tiktok-qui-enflamme-lespagne-707650").as_deref(), Some("707650"));
        assert_eq!(parse("https://mychannels.video/embed/313117").as_deref(), Some("313117"));
        assert_eq!(parse("https://embed.mychannels.video/sdk/production/193993").as_deref(), Some("193993"));
        assert_eq!(parse("https://embed.mychannels.video/script/production/193993").as_deref(), Some("193993"));
        assert_eq!(parse("https://embed.mychannels.video/production/193993").as_deref(), Some("193993"));
        assert_eq!(parse("https://embed.mychannels.video/embed/193993").as_deref(), Some("193993"));
        assert!(!matches("https://www.demorgen.be/snelnieuws/tom-waes~b7457c0d/"));
        assert_eq!(brand_of("https://www.hln.be/video/x-1"), "hln");
        assert_eq!(brand_of("https://mychannels.video/embed/1"), "ad");
        assert_eq!(resolution("1280x720"), (Some(1280), Some(720)));
    }
}
