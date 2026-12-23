//! Bergens Tidende videos: an article's video (`bt.no/<section>/.../<slug>-<n>.html`) and a Vestlendingen episode
//! (`bt.no/spesial/vestlendingen/#!/<id>`), played from Schibsted's SVP asset API (yt-dlp's VGTV, vendor `bt`).

use super::common::search;
use crate::extract::util::{date_from_unix, jnum, jstr};
use crate::extract::{ExtractError, Extracted, Format, Http, Media, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
enum Kind {
    Article,
    Vestlendingen(String),
}

fn kind(url: &str) -> Option<Kind> {
    if let Some(c) = crate::extract::util::regex_cached(r"^https?://(?:www\.)?bt\.no/spesial/vestlendingen/#!/(\d+)").ok()?.captures(url) {
        return Some(Kind::Vestlendingen(c[1].to_string()));
    }
    crate::extract::util::regex_cached(r"^https?://(?:www\.)?bt\.no/(?:[^/]+/)+[^/]+-\d+\.html").ok()?.is_match(url).then_some(Kind::Article)
}

pub fn matches(url: &str) -> bool {
    kind(url).is_some()
}

/// Formats of an SVP asset's `streamUrls`.
fn svp_formats(data: &Value) -> Vec<Format> {
    let s = &data["streamUrls"];
    let mut out = Vec::new();
    if let Some(h) = jstr(s, &["hls"]) {
        out.push(Format::hls("hls", &h));
    }
    let mut mp4: Vec<String> = s["pseudostreaming"].as_array().into_iter().flatten().filter_map(|u| u.as_str().map(str::to_string)).collect();
    if let Some(m) = jstr(s, &["mp4"]) {
        mp4.push(m);
    }
    let dims = crate::extract::util::regex_cached(r"(\d+)_(\d+)_(\d+)").unwrap();
    for u in mp4 {
        if out.iter().any(|f: &Format| f.url == u) {
            continue;
        }
        let mut f = Format::http("mp4", &u, "mp4");
        if let Some(c) = dims.captures(&u) {
            f.width = c[1].parse().ok();
            f.height = c[2].parse().ok();
            f.tbr = c[3].parse().ok();
            f.format_id = format!("mp4-{}", &c[3]);
        }
        out.push(f);
    }
    out
}

async fn svp(http: &Http, vendor: &str, app: &str, id: &str, url: &str, extractor: &str) -> Result<Extracted> {
    let data = http.get_json(&format!("https://svp.vg.no/svp/api/v1/{vendor}/assets/{id}?appName={app}-website"), &[]).await.map_err(|e| match e.code {
        "NOT_FOUND" => ExtractError::unavailable(format!("{extractor}: video {id} not found")),
        _ => e,
    })?;
    if jstr(&data, &["status"]).as_deref() == Some("inactive") {
        return Err(ExtractError::unavailable(format!("{extractor}: video {id} is no longer available")));
    }
    let formats = svp_formats(&data);
    if formats.is_empty() {
        let geo = data["streamConfiguration"]["properties"].as_array().is_some_and(|p| p.iter().any(|x| x.as_str() == Some("geoblocked")));
        return Err(if geo {
            ExtractError::new("GEO_BLOCKED", format!("{extractor}: this video plays only in Norway (try --proxy)"))
        } else {
            ExtractError::unavailable(format!("{extractor}: no streams for this video"))
        });
    }
    let ts = jnum(&data, &["published"]).map(|t| t as i64);
    Ok(Extracted::Video(Media {
        id: id.to_string(),
        title: jstr(&data, &["title"]).unwrap_or_else(|| id.to_string()),
        extractor: extractor.into(),
        webpage_url: url.into(),
        description: jstr(&data, &["description"]),
        thumbnail: jstr(&data, &["images", "main"]).map(|t| format!("{t}?t[]=900x506q80")),
        timestamp: ts,
        upload_date: ts.map(date_from_unix),
        duration: jnum(&data, &["duration"]).map(|d| d / 1000.0),
        view_count: jnum(&data, &["displays"]).map(|v| v as u64),
        is_live: Some(jstr(&data, &["streamType"]).as_deref() == Some("live")),
        formats,
        ..Default::default()
    }))
}

pub async fn extract(http: &Http, url: &str) -> Result<Extracted> {
    match kind(url).ok_or_else(|| ExtractError::unsupported(url))? {
        Kind::Vestlendingen(id) => svp(http, "bt", "bttv", &id, url, "bt:vestlendingen").await,
        Kind::Article => {
            let (_, page) = http.get_text(url, &[]).await?;
            let id = search(&page, &[r#"<video[^>]+data-id="(\d+)""#, r#"data-video-id="(\d+)""#, r#"svp\.vg\.no/svp/api/v1/bt/assets/(\d+)"#])
                .ok_or_else(|| ExtractError::unavailable("Bergens Tidende: no video in this article"))?;
            svp(http, "bt", "bttv", &id, url, "bt:article").await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_streams() {
        assert_eq!(kind("http://www.bt.no/nyheter/lokalt/Kjemper-for-internatet-1788214.html"), Some(Kind::Article));
        assert_eq!(kind("http://www.bt.no/spesial/vestlendingen/#!/86588"), Some(Kind::Vestlendingen("86588".into())));
        assert!(!matches("https://www.bt.no/byliv/i/R1yn9W/mathallen-i-bergen"));
        let d = serde_json::json!({"streamUrls": {"hls": "https://a/master.m3u8", "mp4": "https://a/ps_1280_720_3977.mp4",
            "pseudostreaming": ["https://a/ps_1280_720_3977.mp4"]}});
        let f = svp_formats(&d);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1].format_id, "mp4-3977");
        assert_eq!(f[1].height, Some(720));
    }
}
